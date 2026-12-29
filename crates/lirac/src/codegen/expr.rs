//! Expression code generation.

use super::{CodeGenerator, SYSCALL_BUILTINS};
use crate::ast::*;
use crate::checker::Type;
use crate::errors::CodegenError;
use lira_core::bytecode::Constant;
use lira_core::opcode::Opcode;
use std::collections::HashMap;

impl CodeGenerator {
    pub(super) fn generate_expression(&mut self, expr: &Expression) {
        match &expr.kind {
            ExpressionKind::IntLiteral(n) => {
                let idx = self.add_constant(Constant::Int(*n));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(idx);
            }

            ExpressionKind::FloatLiteral(n) => {
                let idx = self.add_constant(Constant::Float(*n));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(idx);
            }

            ExpressionKind::StringLiteral(s) => {
                let idx = self.add_constant(Constant::String(s.clone()));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(idx);
            }

            ExpressionKind::CharLiteral(c) => {
                // Store char as int
                let idx = self.add_constant(Constant::Int(*c as i64));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(idx);
            }

            ExpressionKind::BoolLiteral(b) => {
                let idx = self.add_constant(Constant::Bool(*b));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(idx);
            }

            ExpressionKind::Null => {
                let idx = self.add_constant(Constant::Null);
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(idx);
            }

            ExpressionKind::Identifier(name) => {
                // `this` inside a class method loads the receiver (slot 0 = self)
                if name == "this" {
                    self.emit_opcode(Opcode::LoadLocal);
                    self.emit_u16(0);
                    return;
                }
                // `super` alone loads the receiver; super.method() is handled in
                // the Call path.
                if name == "super" {
                    self.emit_opcode(Opcode::LoadLocal);
                    self.emit_u16(0);
                    return;
                }
                if let Some(slot) = self.lookup_local(name) {
                    if self.is_global_mutable_slot(name, slot) {
                        self.emit_global_cell_load(slot);
                    } else {
                        self.emit_opcode(Opcode::LoadLocal);
                        self.emit_u16(slot);
                    }
                } else if let Some(capture_idx) = self.lookup_capture(name) {
                    // Load from closure captures
                    if self.capture_global_mutables.contains(name) {
                        let _ = self.emit_capture_cell_load(name);
                    } else {
                        self.emit_opcode(Opcode::LoadCapture);
                        self.emit_u8(capture_idx);
                    }
                } else if let Some(&const_idx) = self.module_consts.get(name) {
                    // Load module-level constant
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(const_idx);
                } else {
                    // Check if it's a function reference
                    self.emit_function_reference(name);
                }
            }

            ExpressionKind::Binary { left, op, right } => {
                // Special handling for null coalescing (short-circuit evaluation)
                if *op == BinaryOp::NullCoalesce {
                    // a ?? b: if a is null, evaluate b; otherwise use a
                    let result_type = self.sema.expr_types.get(&expr.id).cloned();
                    self.generate_expression_as(left, result_type.as_ref());
                    // Duplicate the left value for the null check
                    self.emit_opcode(Opcode::Dup);
                    // Push null constant
                    let null_idx = self.add_constant(Constant::Null);
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(null_idx);
                    // Compare: stack now has [left, (left == null)]
                    self.emit_opcode(Opcode::Eq);
                    // If NOT null (comparison is false), jump to end
                    self.emit_opcode(Opcode::JumpIfFalse);
                    let end_jump = self.current_offset();
                    self.emit_i16(0);
                    // Left was null - pop the null value.
                    self.emit_opcode(Opcode::Pop);
                    // Evaluate right side
                    self.generate_expression_as(right, result_type.as_ref());
                    // Patch the jump to here
                    self.patch_jump(end_jump, self.current_offset());
                    return;
                }

                self.generate_expression(left);
                self.generate_expression(right);

                let both_int = self.checked_is_int(left) && self.checked_is_int(right);
                let both_float = self.checked_is_float(left) && self.checked_is_float(right);

                let opcode = match op {
                    BinaryOp::Add => {
                        if both_int {
                            Opcode::IAdd
                        } else if both_float {
                            Opcode::FAdd
                        } else {
                            Opcode::Add
                        }
                    }
                    BinaryOp::Sub => {
                        if both_int {
                            Opcode::ISub
                        } else if both_float {
                            Opcode::FSub
                        } else {
                            Opcode::Sub
                        }
                    }
                    BinaryOp::Mul => {
                        if both_int {
                            Opcode::IMul
                        } else if both_float {
                            Opcode::FMul
                        } else {
                            Opcode::Mul
                        }
                    }
                    BinaryOp::Div => {
                        if both_int {
                            Opcode::IDiv
                        } else if both_float {
                            Opcode::FDiv
                        } else {
                            Opcode::Div
                        }
                    }
                    BinaryOp::Mod => {
                        if both_int {
                            Opcode::IMod
                        } else if both_float {
                            Opcode::FMod
                        } else {
                            Opcode::Mod
                        }
                    }
                    BinaryOp::Pow => Opcode::Pow,
                    BinaryOp::Eq => {
                        if both_int {
                            Opcode::IEq
                        } else if both_float {
                            Opcode::FEq
                        } else {
                            Opcode::Eq
                        }
                    }
                    BinaryOp::Ne => {
                        if both_int {
                            Opcode::INe
                        } else if both_float {
                            Opcode::FNe
                        } else {
                            Opcode::Ne
                        }
                    }
                    BinaryOp::Lt => {
                        if both_int {
                            Opcode::ILt
                        } else if both_float {
                            Opcode::FLt
                        } else {
                            Opcode::Lt
                        }
                    }
                    BinaryOp::Le => {
                        if both_int {
                            Opcode::ILe
                        } else if both_float {
                            Opcode::FLe
                        } else {
                            Opcode::Le
                        }
                    }
                    BinaryOp::Gt => {
                        if both_int {
                            Opcode::IGt
                        } else if both_float {
                            Opcode::FGt
                        } else {
                            Opcode::Gt
                        }
                    }
                    BinaryOp::Ge => {
                        if both_int {
                            Opcode::IGe
                        } else if both_float {
                            Opcode::FGe
                        } else {
                            Opcode::Ge
                        }
                    }
                    BinaryOp::And => Opcode::And,
                    BinaryOp::Or => Opcode::Or,
                    BinaryOp::BitAnd => Opcode::BitAnd,
                    BinaryOp::BitOr => Opcode::BitOr,
                    BinaryOp::BitXor => Opcode::BitXor,
                    BinaryOp::Shl => Opcode::Shl,
                    BinaryOp::Shr => Opcode::Shr,
                    BinaryOp::UShr => Opcode::UShr,
                    _ => {
                        self.errors.push(CodegenError::GenericError {
                            message: format!("Unsupported binary operator: {:?}", op),
                        });
                        return;
                    }
                };

                self.emit_opcode(opcode);
            }

            ExpressionKind::Unary { op, operand } => {
                match op {
                    UnaryOp::Neg => {
                        self.generate_expression(operand);
                        let opcode = if self.checked_is_int(operand) {
                            Opcode::INeg
                        } else if self.checked_is_float(operand) {
                            Opcode::FNeg
                        } else {
                            Opcode::Neg
                        };
                        self.emit_opcode(opcode);
                    }
                    UnaryOp::Not => {
                        self.generate_expression(operand);
                        self.emit_opcode(Opcode::Not);
                    }
                    UnaryOp::BitNot => {
                        self.generate_expression(operand);
                        self.emit_opcode(Opcode::BitNot);
                    }
                    UnaryOp::PreInc | UnaryOp::PreDec => {
                        // ++x or --x: increment/decrement and return new value
                        if let ExpressionKind::Identifier(name) = &operand.kind {
                            if let Some(slot) = self.lookup_local(name) {
                                // Load current value
                                if self.is_global_mutable_slot(name, slot) {
                                    self.emit_global_cell_load(slot);
                                } else {
                                    self.emit_opcode(Opcode::LoadLocal);
                                    self.emit_u16(slot);
                                }
                                // Push 1
                                let one = if self.checked_is_float(operand) {
                                    Constant::Float(1.0)
                                } else {
                                    Constant::Int(1)
                                };
                                let one_idx = self.add_constant(one);
                                self.emit_opcode(Opcode::LoadConst);
                                self.emit_u16(one_idx);
                                // Add or subtract (typed: the checker accepts any
                                // numeric operand, so pick the opcode by type)
                                if *op == UnaryOp::PreInc {
                                    if self.checked_is_int(operand) {
                                        self.emit_opcode(Opcode::IAdd);
                                    } else if self.checked_is_float(operand) {
                                        self.emit_opcode(Opcode::FAdd);
                                    } else {
                                        self.emit_opcode(Opcode::Add);
                                    }
                                } else if self.checked_is_int(operand) {
                                    self.emit_opcode(Opcode::ISub);
                                } else if self.checked_is_float(operand) {
                                    self.emit_opcode(Opcode::FSub);
                                } else {
                                    self.emit_opcode(Opcode::Sub);
                                }
                                if self.is_global_mutable_slot(name, slot) {
                                    self.emit_global_cell_store(slot);
                                } else {
                                    // Duplicate the result (new value stays on stack)
                                    self.emit_opcode(Opcode::Dup);
                                    // Store back
                                    self.emit_opcode(Opcode::StoreLocal);
                                    self.emit_u16(slot);
                                }
                            }
                        } else {
                            self.errors.push(CodegenError::GenericError {
                                message: "Increment/decrement requires a variable".to_string(),
                            });
                        }
                    }
                    UnaryOp::PostInc | UnaryOp::PostDec => {
                        // x++ or x--: increment/decrement and return old value
                        if let ExpressionKind::Identifier(name) = &operand.kind {
                            if let Some(slot) = self.lookup_local(name) {
                                // Load current value (this will be the result)
                                if self.is_global_mutable_slot(name, slot) {
                                    self.emit_global_cell_load(slot);
                                } else {
                                    self.emit_opcode(Opcode::LoadLocal);
                                    self.emit_u16(slot);
                                }
                                // Duplicate it (one for result, one for computation)
                                self.emit_opcode(Opcode::Dup);
                                // Push 1
                                let one = if self.checked_is_float(operand) {
                                    Constant::Float(1.0)
                                } else {
                                    Constant::Int(1)
                                };
                                let one_idx = self.add_constant(one);
                                self.emit_opcode(Opcode::LoadConst);
                                self.emit_u16(one_idx);
                                // Add or subtract (typed by operand type)
                                if *op == UnaryOp::PostInc {
                                    if self.checked_is_int(operand) {
                                        self.emit_opcode(Opcode::IAdd);
                                    } else if self.checked_is_float(operand) {
                                        self.emit_opcode(Opcode::FAdd);
                                    } else {
                                        self.emit_opcode(Opcode::Add);
                                    }
                                } else if self.checked_is_int(operand) {
                                    self.emit_opcode(Opcode::ISub);
                                } else if self.checked_is_float(operand) {
                                    self.emit_opcode(Opcode::FSub);
                                } else {
                                    self.emit_opcode(Opcode::Sub);
                                }
                                // Store back (new value)
                                if self.is_global_mutable_slot(name, slot) {
                                    self.emit_global_cell_store_discard_result(slot);
                                } else {
                                    self.emit_opcode(Opcode::StoreLocal);
                                    self.emit_u16(slot);
                                }
                                // The old value is left on the stack from the first Dup
                            }
                        } else {
                            self.errors.push(CodegenError::GenericError {
                                message: "Increment/decrement requires a variable".to_string(),
                            });
                        }
                    }
                }
            }

            ExpressionKind::Call { callee, args, .. } => {
                // Special handling for built-in functions
                if let ExpressionKind::Identifier(name) = &callee.kind {
                    if self.is_codegen_builtin(name) {
                        match name.as_str() {
                            "print" | "println" => {
                                for arg in args {
                                    self.generate_call_argument(&arg.value);
                                }
                                self.emit_opcode(if name == "print" {
                                    Opcode::Print
                                } else {
                                    Opcode::Println
                                });
                                self.emit_void_value();
                                return;
                            }
                            "assert" => {
                                if let Some(argument) = args.first() {
                                    self.generate_call_argument(&argument.value);
                                    self.emit_opcode(Opcode::Assert);
                                    self.emit_void_value();
                                } else {
                                    self.errors.push(CodegenError::GenericError {
                                        message: "assert requires one argument".to_string(),
                                    });
                                }
                                return;
                            }
                            "chan" => {
                                // chan() creates unbuffered channel
                                // chan(n) creates buffered channel with capacity n
                                if args.len() > 1 {
                                    self.errors.push(CodegenError::GenericError {
                                        message: format!(
                                            "chan() accepts at most 1 argument, got {}",
                                            args.len()
                                        ),
                                    });
                                    self.emit_void_value();
                                } else if args.is_empty() {
                                    let idx = self.add_constant(Constant::Int(0));
                                    self.emit_opcode(Opcode::LoadConst);
                                    self.emit_u16(idx);
                                } else {
                                    self.generate_expression(&args[0].value);
                                }
                                if args.len() <= 1 {
                                    self.emit_opcode(Opcode::ChanNew);
                                }
                                return;
                            }
                            "send" => {
                                // send(channel, value)
                                if args.len() >= 2 {
                                    self.generate_expression(&args[0].value); // channel
                                    self.generate_call_argument(&args[1].value); // value
                                    self.emit_opcode(Opcode::ChanSend);
                                    self.emit_void_value();
                                } else {
                                    self.errors.push(CodegenError::GenericError {
                                        message: "send() requires 2 arguments".to_string(),
                                    });
                                }
                                return;
                            }
                            "recv" => {
                                // ChanRecv has an internal pair ABI so the scheduler
                                // can represent closed channels. The language-level
                                // recv contract returns only the payload; a closed
                                // channel therefore leaves null.
                                if !args.is_empty() {
                                    self.generate_expression(&args[0].value);
                                    self.emit_opcode(Opcode::ChanRecv);
                                    self.emit_opcode(Opcode::Pop);
                                } else {
                                    self.errors.push(CodegenError::GenericError {
                                        message: "recv() requires 1 argument".to_string(),
                                    });
                                }
                                return;
                            }
                            "close" => {
                                // close(channel)
                                if !args.is_empty() {
                                    self.generate_expression(&args[0].value);
                                    self.emit_opcode(Opcode::ChanClose);
                                    self.emit_void_value();
                                } else {
                                    self.errors.push(CodegenError::GenericError {
                                        message: "close() requires 1 argument".to_string(),
                                    });
                                }
                                return;
                            }
                            "fiber_yield" => {
                                // fiber_yield() - yield current fiber
                                self.emit_opcode(Opcode::Yield);
                                self.emit_void_value();
                                return;
                            }
                            "collect" => {
                                // collect() - force a garbage collection of cyclic
                                // heap values. Takes no arguments; the VM pushes null
                                // so it composes as a normal expression.
                                self.emit_opcode(Opcode::Collect);
                                return;
                            }
                            "fiber_id" => {
                                // fiber_id() - get current fiber ID
                                self.emit_opcode(Opcode::FiberId);
                                return;
                            }
                            "len" => {
                                // len(array_or_string)
                                if !args.is_empty() {
                                    self.generate_expression(&args[0].value);
                                    self.emit_opcode(Opcode::ArrayLen);
                                } else {
                                    self.errors.push(CodegenError::GenericError {
                                        message: "len() requires 1 argument".to_string(),
                                    });
                                }
                                return;
                            }
                            "push" => {
                                // push(array, value)
                                if args.len() >= 2 {
                                    self.generate_expression(&args[0].value); // array
                                    self.generate_call_argument(&args[1].value); // value
                                    self.emit_opcode(Opcode::ArrayPush);
                                    self.emit_void_value();
                                } else {
                                    self.errors.push(CodegenError::GenericError {
                                        message: "push() requires 2 arguments".to_string(),
                                    });
                                }
                                return;
                            }
                            "pop" => {
                                // pop(array)
                                if !args.is_empty() {
                                    self.generate_expression(&args[0].value);
                                    self.emit_opcode(Opcode::ArrayPop);
                                } else {
                                    self.errors.push(CodegenError::GenericError {
                                        message: "pop() requires 1 argument".to_string(),
                                    });
                                }
                                return;
                            }

                            _ => {}
                        }

                        // Syscall table lookup for builtins that use the generic syscall dispatch
                        if let Some((_, syscall_num, required_args)) = SYSCALL_BUILTINS
                            .iter()
                            .copied()
                            .find(|(n, _, _)| *n == name.as_str())
                        {
                            if args.len() >= required_args {
                                for arg in args {
                                    self.generate_call_argument(&arg.value);
                                }
                                self.emit_opcode(Opcode::Syscall);
                                self.emit_u8(syscall_num);
                            } else {
                                self.errors.push(CodegenError::GenericError {
                                    message: format!(
                                        "{}() requires {} argument{}",
                                        name,
                                        required_args,
                                        if required_args == 1 { "" } else { "s" }
                                    ),
                                });
                            }
                            return;
                        }
                    }
                }

                // Check for method call (obj.method(args))
                if let ExpressionKind::FieldAccess { object, field } = &callee.kind {
                    if self.generate_interface_method_call(object, field, args) {
                        return;
                    }
                    // Collection builtins are represented by dedicated opcodes
                    // in the bytecode VM.  They are still parsed as ordinary
                    // field calls (`xs.pop()`), so handle the statically
                    // recorded array/Any receiver before the generic method
                    // and object-field fallback below.
                    if self.generate_collection_method(object, field, args) {
                        return;
                    }

                    // Check if this is a static method call on a type (e.g., Counter.new())
                    if let ExpressionKind::Identifier(type_name) = &object.kind {
                        // super.method() — direct call to parent's method, bypassing
                        // virtual dispatch.
                        if type_name == "super" {
                            let current_class = self.current_class_name.clone();
                            if let Some(current_class) = current_class {
                                let parent_and_offset = self
                                    .class_parents
                                    .get(&current_class)
                                    .cloned()
                                    .flatten()
                                    .and_then(|parent_class| {
                                        self.struct_methods
                                            .get(&parent_class)
                                            .and_then(|methods| methods.get(field))
                                            .map(|&offset| (parent_class, offset))
                                    });
                                if let Some((parent_class, parent_offset)) = parent_and_offset {
                                    // Push receiver (self = slot 0) as first arg
                                    self.emit_opcode(Opcode::LoadLocal);
                                    self.emit_u16(0);
                                    // Push additional arguments, reordered by
                                    // name and defaulted gaps filled.
                                    let declared = self
                                        .method_params_for(&parent_class, field)
                                        .map(<[Parameter]>::to_vec);
                                    let arg_count = self.emit_ordered_method_args(
                                        args,
                                        declared.as_deref(),
                                        false,
                                    );
                                    let idx = self
                                        .add_constant_internal(Constant::Function(parent_offset));
                                    if parent_offset == 0 {
                                        let mangled_name = format!("{}_{}", parent_class, field);
                                        self.pending_func_patches.push((idx, mangled_name));
                                    }
                                    self.emit_opcode(Opcode::LoadConst);
                                    self.emit_u16(idx);
                                    self.emit_opcode(Opcode::Call);
                                    self.emit_u8((arg_count + 1) as u8);
                                    return;
                                } else {
                                    self.errors.push(CodegenError::GenericError {
                                        message: format!(
                                            "Method '{}' not found on parent class",
                                            field,
                                        ),
                                    });
                                    return;
                                }
                            } else {
                                self.errors.push(CodegenError::GenericError {
                                    message: "'super' can only be used inside a class method"
                                        .to_string(),
                                });
                                return;
                            }
                        }

                        // Check if there's a method in struct_methods for this type
                        let has_static_method = self
                            .struct_methods_for(type_name)
                            .map(|methods| methods.contains_key(field))
                            .unwrap_or(false);

                        if has_static_method {
                            // Static method call - call mangled function directly
                            let mangled_name =
                                format!("{}_{}", self.canonical_impl_owner(type_name), field);

                            // Push arguments, reordered by name and defaulted
                            // gaps filled (static methods carry no receiver).
                            let declared = self
                                .method_params_for(type_name, field)
                                .map(<[Parameter]>::to_vec);
                            let arg_count =
                                self.emit_ordered_method_args(args, declared.as_deref(), true);

                            // Look up the function
                            if let Some(func) =
                                self.functions.iter().find(|f| f.name == mangled_name)
                            {
                                let offset = func.code_offset;
                                let idx = self.add_constant_internal(Constant::Function(offset));
                                if offset == 0 {
                                    self.pending_func_patches.push((idx, mangled_name));
                                }
                                self.emit_opcode(Opcode::LoadConst);
                                self.emit_u16(idx);
                                self.emit_opcode(Opcode::Call);
                                self.emit_u8(arg_count as u8);
                            } else {
                                self.errors.push(CodegenError::GenericError {
                                    message: format!("Method not found: {}", mangled_name),
                                });
                            }
                        } else {
                            // Check if it's an instance method on a variable (c.method())
                            // Prefer semantic type info before falling back to local_types.
                            let var_type = self.expr_type_name(object);

                            if let Some(ref obj_type) = var_type {
                                // Check if there's a method in struct_methods for this type.
                                // Classes are EXCLUDED from this static-dispatch path: they
                                // must dispatch dynamically (method-as-field) so that a call
                                // like `self.speak()` inside an inherited method resolves to
                                // the concrete instance's override, not the ancestor that
                                // declared the method. Structs keep static dispatch.
                                let has_method = !self.class_parents.contains_key(obj_type)
                                    && self
                                        .struct_methods_for(obj_type)
                                        .map(|methods| methods.contains_key(field))
                                        .unwrap_or(false);

                                if has_method {
                                    // Instance method call - call mangled function with self as first arg
                                    let mangled_name = format!(
                                        "{}_{}",
                                        self.canonical_impl_owner(obj_type),
                                        field
                                    );

                                    // Push object as self (first argument)
                                    self.generate_expression(object);

                                    // Push additional arguments, reordered by
                                    // name and defaulted gaps filled.
                                    let declared = self
                                        .method_params_for(obj_type, field)
                                        .map(<[Parameter]>::to_vec);
                                    let arg_count = self.emit_ordered_method_args(
                                        args,
                                        declared.as_deref(),
                                        false,
                                    );

                                    // Look up and call the function
                                    if let Some(func) =
                                        self.functions.iter().find(|f| f.name == mangled_name)
                                    {
                                        let offset = func.code_offset;
                                        let idx =
                                            self.add_constant_internal(Constant::Function(offset));
                                        if offset == 0 {
                                            self.pending_func_patches.push((idx, mangled_name));
                                        }
                                        self.emit_opcode(Opcode::LoadConst);
                                        self.emit_u16(idx);
                                        self.emit_opcode(Opcode::Call);
                                        self.emit_u8((arg_count + 1) as u8); // +1 for self
                                    } else {
                                        self.errors.push(CodegenError::GenericError {
                                            message: format!("Method not found: {}", mangled_name),
                                        });
                                    }
                                } else {
                                    // Check for impl methods (works for all types, not just primitives)
                                    if let Some(methods) = self.impl_methods_for(obj_type) {
                                        if let Some(mangled_name) = methods.get(field).cloned() {
                                            // Get function offset before mutable borrow
                                            let func_offset = self
                                                .functions
                                                .iter()
                                                .find(|f| f.name == mangled_name)
                                                .map(|f| f.code_offset);
                                            if let Some(offset) = func_offset {
                                                // Push self first
                                                self.generate_expression(object);
                                                // Push arguments, reordered by
                                                // name and defaulted gaps filled.
                                                let declared = self
                                                    .method_params_for(obj_type, field)
                                                    .map(<[Parameter]>::to_vec);
                                                let arg_count = self.emit_ordered_method_args(
                                                    args,
                                                    declared.as_deref(),
                                                    false,
                                                );
                                                // Then load function and call
                                                let idx = self.add_constant_internal(
                                                    Constant::Function(offset),
                                                );
                                                if offset == 0 {
                                                    self.pending_func_patches
                                                        .push((idx, mangled_name));
                                                }
                                                self.emit_opcode(Opcode::LoadConst);
                                                self.emit_u16(idx);
                                                self.emit_opcode(Opcode::Call);
                                                self.emit_u8((arg_count + 1) as u8);
                                                return;
                                            }
                                        }
                                    }
                                    // No matching method, fall back to field access
                                    self.generate_expression(object);
                                    // The method is stored as a bound function
                                    // value carrying the receiver; reorder the
                                    // explicit arguments by name and fill
                                    // defaulted gaps before the dynamic call.
                                    let declared = self
                                        .method_params_for(obj_type, field)
                                        .map(<[Parameter]>::to_vec);
                                    let arg_count = self.emit_ordered_method_args(
                                        args,
                                        declared.as_deref(),
                                        false,
                                    );
                                    self.generate_expression(object);
                                    let idx = self.add_constant(Constant::String(field.clone()));
                                    self.emit_opcode(Opcode::GetField);
                                    self.emit_u16(idx);
                                    self.emit_opcode(Opcode::Call);
                                    self.emit_u8((arg_count + 1) as u8);
                                }
                            } else {
                                // No type info - check for primitive impl methods
                                let receiver_type = self.expr_type_name(object);
                                if let Some(ref type_name) = receiver_type {
                                    if let Some(methods) = self.impl_methods_for(type_name) {
                                        if let Some(mangled_name) = methods.get(field).cloned() {
                                            // Get function offset before mutable borrow
                                            let func_offset = self
                                                .functions
                                                .iter()
                                                .find(|f| f.name == mangled_name)
                                                .map(|f| f.code_offset);
                                            if let Some(offset) = func_offset {
                                                // Push self first
                                                self.generate_expression(object);
                                                // Push arguments, reordered by
                                                // name and defaulted gaps filled.
                                                let declared = self
                                                    .method_params_for(type_name, field)
                                                    .map(<[Parameter]>::to_vec);
                                                let arg_count = self.emit_ordered_method_args(
                                                    args,
                                                    declared.as_deref(),
                                                    false,
                                                );
                                                // Then load function and call
                                                let idx = self.add_constant_internal(
                                                    Constant::Function(offset),
                                                );
                                                if offset == 0 {
                                                    self.pending_func_patches
                                                        .push((idx, mangled_name));
                                                }
                                                self.emit_opcode(Opcode::LoadConst);
                                                self.emit_u16(idx);
                                                self.emit_opcode(Opcode::Call);
                                                self.emit_u8((arg_count + 1) as u8);
                                                return;
                                            }
                                        }
                                    }
                                }
                                // Fall back to field access approach
                                self.generate_expression(object);
                                let declared = self
                                    .method_params_for(type_name, field)
                                    .map(<[Parameter]>::to_vec);
                                let arg_count =
                                    self.emit_ordered_method_args(args, declared.as_deref(), false);
                                self.generate_expression(object);
                                let idx = self.add_constant(Constant::String(field.clone()));
                                self.emit_opcode(Opcode::GetField);
                                self.emit_u16(idx);
                                self.emit_opcode(Opcode::Call);
                                self.emit_u8((arg_count + 1) as u8);
                            }
                        }
                    } else {
                        // Object is not an identifier - check for primitive type method
                        let receiver_type = self.expr_type_name(object);

                        if let Some(ref type_name) = receiver_type {
                            // Check if this is a primitive impl method
                            if let Some(methods) = self.impl_methods_for(type_name) {
                                if let Some(mangled_name) = methods.get(field).cloned() {
                                    // Get function offset before mutable borrow
                                    let func_offset = self
                                        .functions
                                        .iter()
                                        .find(|f| f.name == mangled_name)
                                        .map(|f| f.code_offset);
                                    if let Some(offset) = func_offset {
                                        // Push self first
                                        self.generate_expression(object);

                                        // Push arguments, reordered by name and
                                        // defaulted gaps filled.
                                        let declared = self
                                            .method_params_for(type_name, field)
                                            .map(<[Parameter]>::to_vec);
                                        let arg_count = self.emit_ordered_method_args(
                                            args,
                                            declared.as_deref(),
                                            false,
                                        );

                                        // Then load function and call
                                        let idx =
                                            self.add_constant_internal(Constant::Function(offset));
                                        if offset == 0 {
                                            self.pending_func_patches.push((idx, mangled_name));
                                        }
                                        self.emit_opcode(Opcode::LoadConst);
                                        self.emit_u16(idx);
                                        self.emit_opcode(Opcode::Call);
                                        self.emit_u8((arg_count + 1) as u8);
                                        return;
                                    }
                                }
                            }
                        }

                        // Fall back to field access approach for non-primitive objects
                        self.generate_expression(object);

                        let declared = self
                            .expr_type_name(object)
                            .and_then(|receiver_type| self.method_params_for(&receiver_type, field))
                            .map(<[Parameter]>::to_vec);
                        let arg_count =
                            self.emit_ordered_method_args(args, declared.as_deref(), false);

                        self.generate_expression(object);
                        let idx = self.add_constant(Constant::String(field.clone()));
                        self.emit_opcode(Opcode::GetField);
                        self.emit_u16(idx);

                        self.emit_opcode(Opcode::Call);
                        self.emit_u8((arg_count + 1) as u8);
                    }
                } else if let ExpressionKind::EnumVariant {
                    enum_name,
                    variant_name,
                } = &callee.kind
                {
                    // Enum variant constructor call - e.g., Option::Some(42)
                    // Create an enum value object with __enum, __variant, and __data fields
                    self.emit_opcode(Opcode::NewObject);

                    // Set __enum field
                    self.emit_opcode(Opcode::Dup);
                    let enum_str = self.add_constant(Constant::String(enum_name.clone()));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(enum_str);
                    let enum_field = self.add_constant(Constant::String("__enum".to_string()));
                    self.emit_opcode(Opcode::SetField);
                    self.emit_u16(enum_field);

                    // Set __variant field
                    self.emit_opcode(Opcode::Dup);
                    let variant_str = self.add_constant(Constant::String(variant_name.clone()));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(variant_str);
                    let variant_field =
                        self.add_constant(Constant::String("__variant".to_string()));
                    self.emit_opcode(Opcode::SetField);
                    self.emit_u16(variant_field);

                    // Set __data field with the arguments
                    if !args.is_empty() {
                        self.emit_opcode(Opcode::Dup);
                        let expected_payload = match self.expected_expression_type.as_ref() {
                            Some(Type::Result { ok_type, .. }) if variant_name == "Ok" => {
                                Some(ok_type.as_ref().clone())
                            }
                            Some(Type::Result { err_type, .. }) if variant_name == "Err" => {
                                Some(err_type.as_ref().clone())
                            }
                            _ => None,
                        };
                        if args.len() == 1 {
                            // Single argument - store directly
                            self.generate_call_argument_as(
                                &args[0].value,
                                expected_payload.as_ref(),
                            );
                        } else {
                            // Multiple arguments - store as an array.
                            // NewArray pops the size off the stack, so push the
                            // element count first, then ArraySet each element.
                            let count_idx = self.add_constant(Constant::Int(args.len() as i64));
                            self.emit_opcode(Opcode::LoadConst);
                            self.emit_u16(count_idx);
                            self.emit_opcode(Opcode::NewArray);
                            for (i, arg) in args.iter().enumerate() {
                                self.emit_opcode(Opcode::Dup);
                                let idx = self.add_constant(Constant::Int(i as i64));
                                self.emit_opcode(Opcode::LoadConst);
                                self.emit_u16(idx);
                                self.generate_call_argument_as(&arg.value, None);
                                self.emit_opcode(Opcode::ArraySet);
                            }
                        }
                        let data_field = self.add_constant(Constant::String("__data".to_string()));
                        self.emit_opcode(Opcode::SetField);
                        self.emit_u16(data_field);
                    }

                    // Object is left on stack
                } else {
                    // Regular function call
                    // Reorder named arguments into positional (declaration) order
                    // so they bind to the correct parameter slots at runtime. The
                    // checker has already validated names; here we only rearrange.
                    // `None` slots are parameters the caller skipped that have a
                    // default (possibly in the middle of the list).
                    let ordered_slots: Vec<Option<&Argument>> = self.order_call_args(callee, args);

                    // Defaults for this callee, keyed by parameter index, used to
                    // fill skipped middle slots and (below) trailing slots.
                    let defaults: Option<Vec<(usize, Expression)>> = match &callee.kind {
                        ExpressionKind::Identifier(fn_name) => {
                            self.function_defaults.get(fn_name).cloned()
                        }
                        _ => None,
                    };
                    let expected_params = match self.sema.expr_types.get(&callee.id) {
                        Some(Type::Function { params, .. }) => Some(params.clone()),
                        _ => None,
                    };

                    // Push arguments in parameter order, filling each skipped
                    // (defaulted) middle slot with that parameter's default.
                    for (idx, slot) in ordered_slots.iter().enumerate() {
                        match slot {
                            Some(arg) => self.generate_call_argument_as(
                                &arg.value,
                                expected_params.as_ref().and_then(|params| params.get(idx)),
                            ),
                            None => {
                                let default_expr = defaults
                                    .as_ref()
                                    .and_then(|ds| {
                                        ds.iter().find(|(i, _)| *i == idx).map(|(_, e)| e.clone())
                                    })
                                    .expect(
                                        "checker guarantees a skipped slot has a default value",
                                    );
                                self.generate_call_argument_as(
                                    &default_expr,
                                    expected_params.as_ref().and_then(|params| params.get(idx)),
                                );
                            }
                        }
                    }

                    // Fill in any *trailing* default parameter values that the
                    // call omitted entirely (slots beyond `ordered_slots`).
                    let mut total_args = ordered_slots.len();
                    if let ExpressionKind::Identifier(fn_name) = &callee.kind {
                        if let Some(defaults) = self.function_defaults.get(fn_name).cloned() {
                            // Find the expected param count (regular fn or extern fn)
                            let expected_param_count = self
                                .functions
                                .iter()
                                .find(|f| &f.name == fn_name)
                                .map(|f| f.param_count as usize)
                                .or_else(|| {
                                    self.extern_fns.get(fn_name).map(|f| f.param_count as usize)
                                });
                            if let Some(expected_param_count) = expected_param_count {
                                // Generate code for missing default values
                                for (param_idx, default_expr) in defaults {
                                    if param_idx >= ordered_slots.len()
                                        && param_idx < expected_param_count
                                    {
                                        self.generate_call_argument_as(
                                            &default_expr,
                                            expected_params
                                                .as_ref()
                                                .and_then(|params| params.get(param_idx)),
                                        );
                                        total_args += 1;
                                    }
                                }
                            }
                        }
                    }

                    // Direct calls to non-shadowed `extern fn` declarations lower
                    // straight to `Opcode::CallHost` instead of pushing a function
                    // constant and entering a bytecode call frame.
                    let direct_extern_host_name = match &callee.kind {
                        ExpressionKind::Identifier(fn_name)
                            if self.lookup_local(fn_name).is_none()
                                && self.lookup_capture(fn_name).is_none()
                                && !self.global_mutables.contains(fn_name) =>
                        {
                            self.extern_fns
                                .get(fn_name)
                                .map(|info| info.host_name.clone())
                        }
                        _ => None,
                    };

                    if let Some(host_name) = direct_extern_host_name {
                        let Ok(arg_count) = u8::try_from(total_args) else {
                            self.errors.push(CodegenError::GenericError {
                                message: format!(
                                    "Too many arguments to host function '{}': {} (maximum is {})",
                                    host_name,
                                    total_args,
                                    u8::MAX
                                ),
                            });
                            return;
                        };
                        let sym_idx = self.add_constant(Constant::String(host_name));
                        self.emit_opcode(Opcode::CallHost);
                        self.emit_u16(sym_idx);
                        self.emit_u8(arg_count);
                    } else {
                        self.generate_expression(callee);
                        self.emit_opcode(Opcode::Call);
                        self.emit_u8(total_args as u8);
                    }
                }
            }

            ExpressionKind::FieldAccess { object, field } => {
                self.generate_expression(object);

                // Field name as constant
                let idx = self.add_constant(Constant::String(field.clone()));
                self.emit_opcode(Opcode::GetField);
                self.emit_u16(idx);
                self.emit_copy_value();
            }

            ExpressionKind::Index { object, index } => {
                self.generate_expression(object);
                self.generate_expression(index);
                self.emit_opcode(Opcode::ArrayGet);
                self.emit_copy_value();
            }

            ExpressionKind::Array(elements) => {
                let element_expected = match self.expected_expression_type.as_ref() {
                    Some(Type::Array(element)) => Some(element.as_ref().clone()),
                    _ => None,
                };
                // Push element count
                let count_idx = self.add_constant(Constant::Int(elements.len() as i64));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(count_idx);
                self.emit_opcode(Opcode::NewArray);

                // Set elements
                for (i, elem) in elements.iter().enumerate() {
                    self.emit_opcode(Opcode::Dup);
                    let idx = self.add_constant(Constant::Int(i as i64));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(idx);
                    self.generate_expression_as(elem, element_expected.as_ref());
                    self.emit_copy_value();
                    self.emit_opcode(Opcode::ArraySet);
                }
            }

            ExpressionKind::Tuple(elements) => {
                let tuple_expected = match self.expected_expression_type.as_ref() {
                    Some(Type::Tuple(types)) => Some(types.clone()),
                    _ => None,
                };
                // Tuples have a distinct runtime representation. Their
                // element values are copied at construction so nested
                // value-semantic aggregates do not alias the source.
                let count_idx = self.add_constant(Constant::Int(elements.len() as i64));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(count_idx);
                self.emit_opcode(Opcode::NewTuple);

                // Set elements
                for (i, elem) in elements.iter().enumerate() {
                    self.emit_opcode(Opcode::Dup);
                    let idx = self.add_constant(Constant::Int(i as i64));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(idx);
                    self.generate_expression_as(
                        elem,
                        tuple_expected.as_ref().and_then(|types| types.get(i)),
                    );
                    self.emit_copy_value();
                    self.emit_opcode(Opcode::TupleSet);
                }
            }

            ExpressionKind::Assign { target, value } => match &target.kind {
                ExpressionKind::Identifier(name) => {
                    let expected = self
                        .sema
                        .symbol_refs
                        .get(&target.id)
                        .and_then(|symbol| self.sema.symbols.get(symbol))
                        .map(|symbol| symbol.ty.clone());
                    self.generate_expression_as(value, expected.as_ref());
                    self.emit_copy_value();
                    if let Some(slot) = self.lookup_local(name) {
                        if self.is_global_mutable_slot(name, slot) {
                            self.emit_global_cell_store(slot);
                        } else {
                            // Duplicate value so assignment expression has a result
                            self.emit_opcode(Opcode::Dup);
                            self.emit_opcode(Opcode::StoreLocal);
                            self.emit_u16(slot);
                        }
                    } else if self.capture_global_mutables.contains(name) {
                        if !self.emit_capture_cell_store(name) {
                            self.errors
                                .push(CodegenError::UndefinedVariable { name: name.clone() });
                        }
                    } else {
                        self.errors
                            .push(CodegenError::UndefinedVariable { name: name.clone() });
                    }
                    // Stack now has the assigned value as the expression result
                }
                // `obj.field = value` — stash the value in a temp, mutate the
                // object in place (objects are shared refs), then reload the
                // temp so the assignment expression still yields the value.
                ExpressionKind::FieldAccess { object, field } => {
                    let tmp = self.alloc_temp();
                    let expected = self
                        .sema
                        .field_resolution
                        .get(&target.id)
                        .map(|resolution| resolution.resolved_type.clone());
                    self.generate_expression_as(value, expected.as_ref());
                    self.emit_copy_value();
                    self.store_temp(tmp);
                    self.generate_lvalue_object(object);
                    self.load_temp(tmp);
                    let idx = self.add_constant(Constant::String(field.clone()));
                    self.emit_opcode(Opcode::SetField);
                    self.emit_u16(idx);
                    self.load_temp(tmp);
                }
                // `arr[index] = value` — same shape, via ArraySet.
                ExpressionKind::Index { object, index } => {
                    if self.reject_tuple_index_assignment(object) {
                        return;
                    }
                    let tmp = self.alloc_temp();
                    let expected = self
                        .sema
                        .expr_types
                        .get(&object.id)
                        .and_then(|ty| match ty {
                            Type::Array(element) => Some(element.as_ref().clone()),
                            _ => None,
                        });
                    self.generate_expression_as(value, expected.as_ref());
                    self.emit_copy_value();
                    self.store_temp(tmp);
                    self.generate_lvalue_object(object);
                    self.generate_expression(index);
                    self.load_temp(tmp);
                    self.emit_opcode(Opcode::ArraySet);
                    self.load_temp(tmp);
                }
                _ => {
                    self.errors.push(CodegenError::GenericError {
                        message: "Invalid assignment target".to_string(),
                    });
                }
            },

            ExpressionKind::CompoundAssign { target, op, value } => {
                let both_int = self.checked_is_int(target) && self.checked_is_int(value);
                let both_float = self.checked_is_float(target) && self.checked_is_float(value);

                let opcode = match op {
                    BinaryOp::Add => {
                        if both_int {
                            Opcode::IAdd
                        } else if both_float {
                            Opcode::FAdd
                        } else {
                            Opcode::Add
                        }
                    }
                    BinaryOp::Sub => {
                        if both_int {
                            Opcode::ISub
                        } else if both_float {
                            Opcode::FSub
                        } else {
                            Opcode::Sub
                        }
                    }
                    BinaryOp::Mul => {
                        if both_int {
                            Opcode::IMul
                        } else if both_float {
                            Opcode::FMul
                        } else {
                            Opcode::Mul
                        }
                    }
                    BinaryOp::Div => {
                        if both_int {
                            Opcode::IDiv
                        } else if both_float {
                            Opcode::FDiv
                        } else {
                            Opcode::Div
                        }
                    }
                    BinaryOp::Mod => {
                        if both_int {
                            Opcode::IMod
                        } else if both_float {
                            Opcode::FMod
                        } else {
                            Opcode::Mod
                        }
                    }
                    BinaryOp::BitAnd => Opcode::BitAnd,
                    BinaryOp::BitOr => Opcode::BitOr,
                    BinaryOp::BitXor => Opcode::BitXor,
                    BinaryOp::Shl => Opcode::Shl,
                    BinaryOp::Shr => Opcode::Shr,
                    _ => {
                        self.errors.push(CodegenError::GenericError {
                            message: format!("Unsupported compound operator: {:?}", op),
                        });
                        return;
                    }
                };

                match &target.kind {
                    ExpressionKind::Identifier(name) => {
                        self.generate_expression(target);
                        self.generate_expression(value);
                        self.emit_opcode(opcode);
                        if let Some(slot) = self.lookup_local(name) {
                            if self.is_global_mutable_slot(name, slot) {
                                self.emit_global_cell_store(slot);
                            } else {
                                // Duplicate so the compound-assign expression has a result
                                self.emit_opcode(Opcode::Dup);
                                self.emit_opcode(Opcode::StoreLocal);
                                self.emit_u16(slot);
                            }
                        } else if self.capture_global_mutables.contains(name) {
                            if !self.emit_capture_cell_store(name) {
                                self.errors
                                    .push(CodegenError::UndefinedVariable { name: name.clone() });
                            }
                        } else {
                            self.errors
                                .push(CodegenError::UndefinedVariable { name: name.clone() });
                        }
                    }
                    // `obj.field op= value` — evaluate the object once, read the
                    // field, apply the op, write it back in place.
                    ExpressionKind::FieldAccess { object, field } => {
                        let obj_slot = self.alloc_temp();
                        let new_slot = self.alloc_temp();
                        self.generate_expression(object);
                        self.store_temp(obj_slot);
                        self.load_temp(obj_slot);
                        let idx = self.add_constant(Constant::String(field.clone()));
                        self.emit_opcode(Opcode::GetField);
                        self.emit_u16(idx);
                        self.generate_expression(value);
                        self.emit_opcode(opcode);
                        self.store_temp(new_slot);
                        self.load_temp(obj_slot);
                        self.load_temp(new_slot);
                        let idx2 = self.add_constant(Constant::String(field.clone()));
                        self.emit_opcode(Opcode::SetField);
                        self.emit_u16(idx2);
                        self.load_temp(new_slot);
                    }
                    // `arr[index] op= value` — evaluate array and index once.
                    ExpressionKind::Index { object, index } => {
                        if self.reject_tuple_index_assignment(object) {
                            return;
                        }
                        let arr_slot = self.alloc_temp();
                        let idx_slot = self.alloc_temp();
                        let new_slot = self.alloc_temp();
                        self.generate_expression(object);
                        self.store_temp(arr_slot);
                        self.generate_expression(index);
                        self.store_temp(idx_slot);
                        self.load_temp(arr_slot);
                        self.load_temp(idx_slot);
                        self.emit_opcode(Opcode::ArrayGet);
                        self.generate_expression(value);
                        self.emit_opcode(opcode);
                        self.store_temp(new_slot);
                        self.load_temp(arr_slot);
                        self.load_temp(idx_slot);
                        self.load_temp(new_slot);
                        self.emit_opcode(Opcode::ArraySet);
                        self.load_temp(new_slot);
                    }
                    _ => {
                        self.errors.push(CodegenError::GenericError {
                            message: "Invalid compound-assignment target".to_string(),
                        });
                    }
                }
                // Stack now has the assigned value as the expression result
            }

            ExpressionKind::Block(block) => {
                self.push_scope();
                // For block expressions, we need to leave the last expression's value on the stack
                // Generate all but the last statement normally
                let stmt_count = block.statements.len();
                if stmt_count > 0 {
                    for (i, stmt) in block.statements.iter().enumerate() {
                        if i == stmt_count - 1 {
                            // Last statement: if it's an expression, leave value on stack
                            if let StatementKind::Expression(expr) = &stmt.kind {
                                let expected = self.expected_expression_type.clone();
                                self.generate_expression_as(expr, expected.as_ref());
                                // Don't pop - this is the block's value
                            } else {
                                // Not an expression, just generate normally and push null
                                self.generate_statement(stmt);
                                let null_idx = self.add_constant(Constant::Null);
                                self.emit_opcode(Opcode::LoadConst);
                                self.emit_u16(null_idx);
                            }
                        } else {
                            self.generate_statement(stmt);
                        }
                    }
                } else {
                    // Empty block returns null
                    let null_idx = self.add_constant(Constant::Null);
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(null_idx);
                }
                self.pop_scope();
            }

            ExpressionKind::IfExpr {
                condition,
                then_expr,
                else_expr,
            } => {
                self.generate_expression(condition);

                self.emit_opcode(Opcode::JumpIfFalse);
                let else_jump = self.current_offset();
                self.emit_i16(0);

                let expected = self.expected_expression_type.clone();
                self.generate_expression_as(then_expr, expected.as_ref());

                self.emit_opcode(Opcode::Jump);
                let end_jump = self.current_offset();
                self.emit_i16(0);

                self.patch_jump(else_jump, self.current_offset());
                self.generate_expression_as(else_expr, expected.as_ref());

                self.patch_jump(end_jump, self.current_offset());

                // A call nested in the final branch is not the return
                // expression itself: both branches converge here and the
                // enclosing return must still run.  Keep the direct-tail-call
                // marker from leaking out of the conditional, otherwise the
                // final branch is rewritten to `TailCall` while the first
                // branch jumps into the caller's following code.
                self.trailing_call = None;
            }

            ExpressionKind::Match { subject, arms } => {
                // Evaluate subject once and store it
                self.generate_expression(subject);
                let subject_slot = self.next_local;
                self.next_local += 1;
                self.emit_opcode(Opcode::StoreLocal);
                self.emit_u16(subject_slot);

                let mut end_jumps = Vec::new();
                let mut next_arm_patches = Vec::new();

                for (i, arm) in arms.iter().enumerate() {
                    // Patch previous arm's "next arm" jump to here
                    for patch in next_arm_patches.drain(..) {
                        self.patch_jump(patch, self.current_offset());
                    }

                    // Create scope for this arm's pattern bindings
                    self.push_scope();

                    let alternatives = match expand_or_pattern(&arm.pattern) {
                        Ok(alternatives) if !alternatives.is_empty() => alternatives,
                        Ok(_) => {
                            self.errors.push(CodegenError::GenericError {
                                message: "or-pattern has no alternatives".to_string(),
                            });
                            vec![arm.pattern.clone()]
                        }
                        Err(message) => {
                            self.errors.push(CodegenError::GenericError { message });
                            vec![arm.pattern.clone()]
                        }
                    };

                    // Every alternative is checked to bind the same names. Give
                    // those names one canonical set of slots so the shared guard
                    // and body read whichever alternative actually matched.
                    let mut binding_names = Vec::new();
                    self.collect_pattern_bindings(&alternatives[0], &mut binding_names);
                    let mut binding_slots = HashMap::new();
                    for name in binding_names {
                        binding_slots
                            .entry(name.clone())
                            .or_insert_with(|| self.define_local(&name));
                    }

                    let mut success_patches = Vec::new();
                    let mut pending_failure = None;
                    for (alternative_index, alternative) in alternatives.iter().enumerate() {
                        if let Some(patch) = pending_failure.take() {
                            self.patch_jump(patch, self.current_offset());
                        }

                        self.emit_opcode(Opcode::LoadLocal);
                        self.emit_u16(subject_slot);
                        let always_matches = self.generate_pattern_check(alternative);
                        let failure_patch = if always_matches {
                            None
                        } else {
                            self.emit_opcode(Opcode::JumpIfFalse);
                            let patch = self.current_offset();
                            self.emit_i16(0);
                            Some(patch)
                        };

                        self.emit_opcode(Opcode::LoadLocal);
                        self.emit_u16(subject_slot);
                        self.bind_pattern_variables_to(alternative, Some(&binding_slots));

                        let has_later_alternative =
                            !always_matches && alternative_index + 1 < alternatives.len();
                        if has_later_alternative {
                            self.emit_opcode(Opcode::Jump);
                            success_patches.push(self.current_offset());
                            self.emit_i16(0);
                            pending_failure = failure_patch;
                        } else {
                            if let Some(patch) = failure_patch {
                                next_arm_patches.push(patch);
                            }
                            break;
                        }
                    }
                    let matched_offset = self.current_offset();
                    for patch in success_patches {
                        self.patch_jump(patch, matched_offset);
                    }

                    // Handle guard if present
                    if let Some(guard) = &arm.guard {
                        self.generate_expression(guard);
                        self.emit_opcode(Opcode::JumpIfFalse);
                        next_arm_patches.push(self.current_offset());
                        self.emit_i16(0);
                    }

                    // Generate arm body
                    let expected = self.expected_expression_type.clone();
                    self.generate_expression_as(&arm.body, expected.as_ref());

                    // Pop the arm scope
                    self.pop_scope();

                    // Jump to end after body (skip remaining arms)
                    if i < arms.len() - 1 {
                        self.emit_opcode(Opcode::Jump);
                        end_jumps.push(self.current_offset());
                        self.emit_i16(0);
                    }
                }

                // If the last arm could fail (e.g., literal pattern), we need a fallthrough
                // For successful arms, they jump to end
                if !next_arm_patches.is_empty() {
                    // Some arm could fail - need fallthrough handling
                    // Jump over the null push if we got here via normal flow (last arm succeeded)
                    self.emit_opcode(Opcode::Jump);
                    let skip_null = self.current_offset();
                    self.emit_i16(0);

                    // Patch failed arm jumps to here (push null)
                    for patch in next_arm_patches {
                        self.patch_jump(patch, self.current_offset());
                    }
                    // Push null for non-exhaustive match
                    let null_idx = self.add_constant(Constant::Null);
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(null_idx);

                    // Patch the skip jump
                    self.patch_jump(skip_null, self.current_offset());
                }

                // Patch all successful arm jumps to here
                let end = self.current_offset();
                for jump in end_jumps {
                    self.patch_jump(jump, end);
                }

                // As with `if`, an arm body may end in a call, but a match
                // expression has multiple control-flow paths that merge at
                // `end`; its caller must emit the single return boundary.
                self.trailing_call = None;
            }

            ExpressionKind::Spawn(inner) => {
                self.generate_spawn(inner);
            }

            ExpressionKind::Select(arms) => {
                // Select bytecode layout (the VM `Select` opcode owns the
                // try-all-arms-then-maybe-park decision; see vm::execute_select):
                //
                //   <push operands for every arm, in arm order>
                //   Select arm_count [tag × arm_count] [i16 body_rel × arm_count]
                //   <arm 0 body> Jump end
                //   <arm 1 body> Jump end
                //   ...
                //
                // Operands per arm: recv pushes the channel; send pushes channel
                // then value; default pushes nothing. Tags: 0=recv, 1=send,
                // 2=default. Each i16 body offset is patched to its body.

                // 1. Push per-arm operands in arm order.
                for arm in arms.iter() {
                    match &arm.kind {
                        SelectArmKind::Recv { channel, .. } => {
                            self.generate_expression(channel);
                        }
                        SelectArmKind::Send { channel, value } => {
                            self.generate_expression(channel);
                            self.generate_call_argument(value);
                        }
                        SelectArmKind::Default => {}
                    }
                }

                // 2. Emit the Select opcode + arm count + tag table.
                self.emit_opcode(Opcode::Select);
                self.emit_u8(arms.len() as u8);
                for arm in arms.iter() {
                    let tag = match &arm.kind {
                        SelectArmKind::Recv { .. } => 0u8,
                        SelectArmKind::Send { .. } => 1u8,
                        SelectArmKind::Default => 2u8,
                    };
                    self.emit_u8(tag);
                }

                // 3. Emit the body-offset table (placeholders, patched later).
                let mut table_offsets = Vec::with_capacity(arms.len());
                for _ in arms.iter() {
                    table_offsets.push(self.current_offset());
                    self.emit_i16(0);
                }

                // 4. Emit each arm body in order, recording its offset.
                let mut body_offsets = vec![0usize; arms.len()];
                let mut end_jumps = Vec::new();
                for (i, arm) in arms.iter().enumerate() {
                    body_offsets[i] = self.current_offset();

                    // For a recv arm binding a variable, the VM pushed the
                    // received value; store it into the bound local.
                    if let SelectArmKind::Recv {
                        variable: Some(var),
                        ..
                    } = &arm.kind
                    {
                        let slot = self.define_local(var);
                        self.emit_copy_value();
                        self.emit_opcode(Opcode::StoreLocal);
                        self.emit_u16(slot);
                    } else if let SelectArmKind::Recv { variable: None, .. } = &arm.kind {
                        // Recv with no binding still leaves the value on the
                        // stack; discard it.
                        self.emit_opcode(Opcode::Pop);
                    }

                    self.generate_expression(&arm.body);

                    // Jump to end after body.
                    self.emit_opcode(Opcode::Jump);
                    end_jumps.push(self.current_offset());
                    self.emit_i16(0);
                }

                // 5. Patch the body-offset table entries.
                for (i, table_offset) in table_offsets.into_iter().enumerate() {
                    self.patch_jump(table_offset, body_offsets[i]);
                }

                // Patch end jumps.
                let end = self.current_offset();
                for jump in end_jumps {
                    self.patch_jump(jump, end);
                }

                // Select arms also converge after their bodies.  Do not let
                // the last arm's call masquerade as a direct tail call of the
                // whole expression.
                self.trailing_call = None;
            }

            ExpressionKind::StructLiteral { name, fields } => {
                // Classes retain reference identity; all other named and
                // anonymous struct literals are value-semantic aggregates.
                if name
                    .as_ref()
                    .is_some_and(|type_name| self.class_parents.contains_key(type_name))
                {
                    self.emit_opcode(Opcode::NewObject);
                } else {
                    self.emit_opcode(Opcode::NewStruct);
                }

                // Set each field
                for (field_name, value) in fields {
                    // Duplicate the object reference (it needs to stay on stack)
                    self.emit_opcode(Opcode::Dup);

                    // Generate the value expression
                    let expected = self.expected_field_type(expr, field_name);
                    self.generate_expression_as(value, expected.as_ref());
                    self.emit_copy_value();

                    // Set the field
                    let idx = self.add_constant(Constant::String(field_name.clone()));
                    self.emit_opcode(Opcode::SetField);
                    self.emit_u16(idx);
                }

                // Attach methods to the object. For a class this includes
                // methods inherited from its ancestors (subclass overrides win),
                // so a subclass instance carries the correct concrete method for
                // every name it responds to.
                if let Some(struct_name) = name {
                    let methods = self.resolve_type_methods(struct_name);
                    // Deterministic emission order for stable bytecode.
                    let mut methods: Vec<(String, usize)> = methods.into_iter().collect();
                    methods.sort();
                    for (method_name, method_offset) in methods {
                        // Duplicate the object reference
                        self.emit_opcode(Opcode::Dup);

                        // Load the method as a function value
                        let func_idx = self.add_constant(Constant::Function(method_offset));
                        self.emit_opcode(Opcode::LoadConst);
                        self.emit_u16(func_idx);

                        // Set the method as a field on the object
                        let name_idx = self.add_constant(Constant::String(method_name));
                        self.emit_opcode(Opcode::SetField);
                        self.emit_u16(name_idx);
                    }
                }

                // Object is left on the stack
            }

            // Unimplemented expressions
            ExpressionKind::Lambda { params, body } => {
                self.generate_lambda_closure(params, body, true);
            }

            ExpressionKind::EnumVariant {
                enum_name,
                variant_name,
            } => {
                // Create an enum value as an object with __enum and __variant fields
                self.emit_opcode(Opcode::NewObject);

                // Set __enum field
                self.emit_opcode(Opcode::Dup);
                let enum_str = self.add_constant(Constant::String(enum_name.clone()));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(enum_str);
                let enum_field = self.add_constant(Constant::String("__enum".to_string()));
                self.emit_opcode(Opcode::SetField);
                self.emit_u16(enum_field);

                // Set __variant field
                self.emit_opcode(Opcode::Dup);
                let variant_str = self.add_constant(Constant::String(variant_name.clone()));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(variant_str);
                let variant_field = self.add_constant(Constant::String("__variant".to_string()));
                self.emit_opcode(Opcode::SetField);
                self.emit_u16(variant_field);

                // Object is left on stack
            }

            ExpressionKind::TypeCheck {
                expr: inner,
                type_expr: _,
            } => {
                // Evaluate the expression
                self.generate_expression(inner);
                // `any` is a checker-level universal target, not a VM runtime
                // category. Still evaluate the operand exactly once so calls,
                // assignments, and other side effects retain their semantics.
                match self.sema.type_check_targets.get(&expr.id).cloned() {
                    Some(Type::Any) => {
                        self.emit_opcode(Opcode::Pop);
                        let true_idx = self.add_constant(Constant::Bool(true));
                        self.emit_opcode(Opcode::LoadConst);
                        self.emit_u16(true_idx);
                    }
                    Some(Type::Interface(interface_name)) => {
                        let source = self.sema.expr_types.get(&inner.id).cloned();
                        self.emit_interface_is(&interface_name, source.as_ref());
                    }
                    Some(target) => {
                        self.emit_opcode(Opcode::TypeIs);
                        self.emit_u8(Self::resolved_type_to_id(&target));
                    }
                    None => {
                        self.errors.push(CodegenError::GenericError {
                            message: format!(
                                "Missing resolved type-check target for expression {}",
                                expr.id
                            ),
                        });
                        self.emit_opcode(Opcode::Pop);
                        let false_idx = self.add_constant(Constant::Bool(false));
                        self.emit_opcode(Opcode::LoadConst);
                        self.emit_u16(false_idx);
                    }
                }
            }

            ExpressionKind::Cast {
                expr: inner,
                type_expr,
            } => {
                // Evaluate the expression
                let expected = self.interface_type_expr(Some(type_expr));
                self.generate_expression_as(inner, expected.as_ref());
                if expected.is_some() {
                    return;
                }
                // Emit Cast opcode with type id
                let type_id = self.type_expr_to_id(type_expr);
                self.emit_opcode(Opcode::Cast);
                self.emit_u8(type_id);
            }

            ExpressionKind::OptionalAccess { object, field } => {
                // Evaluate object
                self.generate_expression(object);
                // Duplicate for null check
                self.emit_opcode(Opcode::Dup);
                // Push null
                let null_idx = self.add_constant(Constant::Null);
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(null_idx);
                // Check if equal to null
                self.emit_opcode(Opcode::Eq);
                // If null, jump to push null result
                self.emit_opcode(Opcode::JumpIfTrue);
                let null_jump = self.current_offset();
                self.emit_i16(0);
                // Not null - get field
                let field_idx = self.add_constant(Constant::String(field.clone()));
                self.emit_opcode(Opcode::GetField);
                self.emit_u16(field_idx);
                self.emit_copy_value();
                // Jump over null case
                self.emit_opcode(Opcode::Jump);
                let end_jump = self.current_offset();
                self.emit_i16(0);
                // Null case - pop the null object, push null result
                self.patch_jump(null_jump, self.current_offset());
                self.emit_opcode(Opcode::Pop);
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(null_idx);
                // End
                self.patch_jump(end_jump, self.current_offset());
            }

            ExpressionKind::Range {
                start,
                end,
                inclusive,
            } => {
                // Create range as object with start, end, inclusive fields
                self.emit_opcode(Opcode::NewObject);
                // Set start field
                if let Some(start_expr) = start {
                    self.emit_opcode(Opcode::Dup);
                    self.generate_expression(start_expr);
                    let start_field = self.add_constant(Constant::String("start".to_string()));
                    self.emit_opcode(Opcode::SetField);
                    self.emit_u16(start_field);
                }
                // Set end field
                if let Some(end_expr) = end {
                    self.emit_opcode(Opcode::Dup);
                    self.generate_expression(end_expr);
                    let end_field = self.add_constant(Constant::String("end".to_string()));
                    self.emit_opcode(Opcode::SetField);
                    self.emit_u16(end_field);
                }
                // Set inclusive field
                self.emit_opcode(Opcode::Dup);
                let inclusive_val = self.add_constant(Constant::Bool(*inclusive));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(inclusive_val);
                let inclusive_field = self.add_constant(Constant::String("inclusive".to_string()));
                self.emit_opcode(Opcode::SetField);
                self.emit_u16(inclusive_field);
            }

            ExpressionKind::Map(pairs) => {
                self.emit_opcode(Opcode::NewObject);

                for (key, value) in pairs {
                    match &key.kind {
                        ExpressionKind::StringLiteral(s) => {
                            self.emit_opcode(Opcode::Dup);
                            self.generate_expression(value);
                            self.emit_copy_value();
                            let key_idx = self.add_constant(Constant::String(s.clone()));
                            self.emit_opcode(Opcode::SetField);
                            self.emit_u16(key_idx);
                        }
                        _ => {
                            self.errors.push(CodegenError::GenericError {
                                message: "Map literal keys must be string literals".to_string(),
                            });
                        }
                    }
                }
            }

            ExpressionKind::Path { segments } => {
                // Handle qualified paths like module::function
                if let Some(last) = segments.last() {
                    // Try to resolve as local or function
                    if let Some(slot) = self.lookup_local(last) {
                        self.emit_opcode(Opcode::LoadLocal);
                        self.emit_u16(slot);
                    } else if let Some(func) = self.functions.iter().find(|f| f.name == *last) {
                        let offset = func.code_offset;
                        let idx = self.add_constant_internal(Constant::Function(offset));
                        self.emit_opcode(Opcode::LoadConst);
                        self.emit_u16(idx);
                    } else {
                        self.errors.push(CodegenError::GenericError {
                            message: format!("Unknown path: {}", segments.join("::")),
                        });
                    }
                }
            }

            ExpressionKind::Try(inner) => {
                // Try expression - unwrap Optional or Result, early return on error
                self.generate_expression(inner);
                // Stack: [value]

                // First check for null (Optional case)
                self.emit_opcode(Opcode::Dup);
                self.emit_opcode(Opcode::TypeIs);
                self.emit_u8(0); // 0 = null type

                self.emit_opcode(Opcode::JumpIfFalse);
                let not_null_jump = self.current_offset();
                self.emit_i16(0); // placeholder

                // Value is null - return it
                self.emit_opcode(Opcode::Return);

                // Not null - check for Result type
                self.patch_jump(not_null_jump, self.current_offset());
                // Stack: [value]

                // Check if value is an object (type 6)
                self.emit_opcode(Opcode::Dup);
                self.emit_opcode(Opcode::TypeIs);
                self.emit_u8(6); // 6 = object type

                self.emit_opcode(Opcode::JumpIfFalse);
                let not_object_jump = self.current_offset();
                self.emit_i16(0);

                // It's an object - check if it's a Result by checking __enum field
                self.emit_opcode(Opcode::Dup);
                let enum_field = self.add_constant(Constant::String("__enum".to_string()));
                self.emit_opcode(Opcode::GetField);
                self.emit_u16(enum_field);
                // Stack: [value, enum_name]

                let result_str = self.add_constant(Constant::String("Result".to_string()));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(result_str);
                self.emit_opcode(Opcode::Eq);
                // Stack: [value, is_result]

                self.emit_opcode(Opcode::JumpIfFalse);
                let not_result_jump = self.current_offset();
                self.emit_i16(0);

                // It's a Result - check if it's Err
                self.emit_opcode(Opcode::Dup);
                let variant_field = self.add_constant(Constant::String("__variant".to_string()));
                self.emit_opcode(Opcode::GetField);
                self.emit_u16(variant_field);
                // Stack: [value, variant_name]

                let err_str = self.add_constant(Constant::String("Err".to_string()));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(err_str);
                self.emit_opcode(Opcode::Eq);
                // Stack: [value, is_err]

                self.emit_opcode(Opcode::JumpIfFalse);
                let not_err_jump = self.current_offset();
                self.emit_i16(0);

                // It's an Err - return the Result early
                self.emit_opcode(Opcode::Return);

                // It's Ok - extract __data
                self.patch_jump(not_err_jump, self.current_offset());
                let data_field = self.add_constant(Constant::String("__data".to_string()));
                self.emit_opcode(Opcode::GetField);
                self.emit_u16(data_field);
                self.emit_copy_value();
                // Stack: [unwrapped_value]

                self.emit_opcode(Opcode::Jump);
                let end_jump = self.current_offset();
                self.emit_i16(0);

                // Not a Result - just leave value as-is
                self.patch_jump(not_result_jump, self.current_offset());
                self.patch_jump(not_object_jump, self.current_offset());
                // Stack: [value]

                self.patch_jump(end_jump, self.current_offset());
            }

            ExpressionKind::MethodCall {
                receiver,
                method,
                args,
                type_args: _, // Type-erased at runtime (monomorphization deferred, ROADMAP T7.6)
            } => {
                if self.generate_interface_method_call(receiver, method, args) {
                    return;
                }
                // Check if this is a method call on a primitive type
                let receiver_type = self.expr_type_name(receiver);

                if let Some(type_name) = receiver_type {
                    // Check if this is a primitive impl method
                    if let Some(methods) = self.impl_methods_for(&type_name) {
                        if let Some(mangled_name) = methods.get(method).cloned() {
                            // Get function offset before mutable borrow
                            let func_offset = self
                                .functions
                                .iter()
                                .find(|f| f.name == mangled_name)
                                .map(|f| f.code_offset);
                            if let Some(offset) = func_offset {
                                // Push self first
                                self.generate_expression(receiver);

                                // Push arguments, reordered by name and
                                // defaulted gaps filled.
                                let declared = self
                                    .method_params_for(&type_name, method)
                                    .map(<[Parameter]>::to_vec);
                                let arg_count =
                                    self.emit_ordered_method_args(args, declared.as_deref(), false);

                                // Then load function and call
                                let idx = self.add_constant_internal(Constant::Function(offset));
                                if offset == 0 {
                                    self.pending_func_patches.push((idx, mangled_name));
                                }
                                self.emit_opcode(Opcode::LoadConst);
                                self.emit_u16(idx);
                                self.emit_opcode(Opcode::Call);
                                self.emit_u8((arg_count + 1) as u8);
                                return;
                            }
                        }
                    }
                }

                // Object method call - use GetField approach
                self.generate_expression(receiver);
                self.emit_opcode(Opcode::Dup);
                let method_idx = self.add_constant(Constant::String(method.clone()));
                self.emit_opcode(Opcode::GetField);
                self.emit_u16(method_idx);
                let declared = self
                    .expr_type_name(receiver)
                    .and_then(|receiver_type| self.method_params_for(&receiver_type, method))
                    .map(<[Parameter]>::to_vec);
                let arg_count = self.emit_ordered_method_args(args, declared.as_deref(), false);
                self.emit_opcode(Opcode::Call);
                self.emit_u8((arg_count + 1) as u8);
            }
        }
    }
}

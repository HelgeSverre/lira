//! Statement, block, function/method body, and loop code generation.

use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;

use super::{CodeGenerator, FunctionInfo, LoopContext};
use crate::ast::*;
use crate::checker::Type;
use crate::errors::CodegenError;
use lira_core::bytecode::Constant;
use lira_core::opcode::Opcode;

impl CodeGenerator {
    pub(super) fn generate_statement(&mut self, stmt: &Statement) {
        // Track source location for debug info
        let start_offset = self.current_offset();
        let line = stmt.span.line as u32;
        let column = stmt.span.column as u32;

        match &stmt.kind {
            StatementKind::VarDecl {
                pattern,
                initializer,
                ..
            } => {
                if let Some(init) = initializer {
                    // Generate the initializer value
                    let expected = self.binding_type(pattern);
                    self.generate_expression_as(init, expected.as_ref());

                    // Bind the pattern (handles both simple variables and destructuring)
                    self.generate_pattern_binding(pattern, init);
                } else {
                    // No initializer - just define the variable slots
                    if let PatternKind::Variable(name) = &pattern.kind {
                        if self.is_global_mutable(name) {
                            let slot = self.define_local(name);
                            let null_idx = self.add_constant(Constant::Null);
                            self.emit_opcode(Opcode::LoadConst);
                            self.emit_u16(null_idx);
                            self.emit_new_global_cell();
                            self.emit_opcode(Opcode::StoreLocal);
                            self.emit_u16(slot);
                        } else {
                            self.define_pattern_locals(pattern);
                        }
                    } else {
                        self.define_pattern_locals(pattern);
                    }
                }
            }

            StatementKind::ConstDecl {
                name, initializer, ..
            } => {
                let slot = self.define_local(name);
                let expected = self.const_binding_type(stmt);
                if let Some(expected_type) = expected.as_ref() {
                    self.define_local_type(name, &expected_type.display_name());
                }
                self.generate_expression_as(initializer, expected.as_ref());
                self.emit_opcode(Opcode::StoreLocal);
                self.emit_u16(slot);
            }

            StatementKind::FnDecl {
                name,
                params,
                return_type,
                body,
                ..
            } => {
                // Find function index
                let Some(func_idx) = self.functions.iter().position(|f| f.name == *name) else {
                    self.errors.push(CodegenError::GenericError {
                        message: format!(
                            "Function '{}' not found in function table (nested functions inside blocks are not supported)",
                            name
                        ),
                    });
                    return;
                };

                // Save and initialize frame state
                let captures = self
                    .function_global_captures
                    .get(name)
                    .cloned()
                    .unwrap_or_default();
                let expected_return = self.interface_adapted_type_expr(return_type.as_ref(), None);
                let prev_frame = self.enter_frame(captures, expected_return);

                // Record function offset
                let func_offset = self.current_offset();
                self.functions[func_idx].code_offset = func_offset;
                self.debug_info
                    .add_function_symbol(func_offset as u32, name.clone());

                // Define parameters as locals and track their types
                for param in params {
                    self.define_local(&param.name);
                    // Record parameter type for method dispatch
                    let type_name = self.type_expr_to_string(&param.type_ann);
                    self.define_local_type(&param.name, &type_name);
                }

                // Generate body
                let has_tail_return = self.generate_function_body(body);

                // Effect-only bodies and bodies whose final statement is not a
                // value expression fall through to the bytecode ABI's null
                // return.  A value-producing tail already emitted Return (or
                // TailCall) and must not be popped or returned a second time.
                if !has_tail_return {
                    self.emit_opcode(Opcode::LoadConst);
                    let null_idx = self.add_constant(Constant::Null);
                    self.emit_u16(null_idx);
                    self.emit_opcode(Opcode::Return);
                }

                // Record local count
                self.functions[func_idx].local_count = self.next_local;

                // Restore state
                self.leave_frame(prev_frame);
            }

            StatementKind::Expression(expr) => {
                self.generate_expression(expr);
                self.emit_opcode(Opcode::Pop); // Discard the expression result
            }

            StatementKind::Return(value) => {
                if let Some(expr) = value {
                    let before = self.code.len();
                    let expected = self.current_return_type.clone();
                    self.generate_expression_as(expr, expected.as_ref());
                    // Tail-call optimisation: if the return value lowered to a
                    // call as its final instruction, rewrite that `Call n` into
                    // `TailCall n` and omit the `Return` opcode. `trailing_call`
                    // is maintained by `emit_opcode`; the offset/length checks
                    // ensure the call belongs to this expression and is truly
                    // last. Scanning raw bytes is unsound: an operand byte of
                    // the final instruction (e.g. the low byte of a LoadConst
                    // index) can equal the `Call` opcode value.
                    let direct_tail_call = match self.trailing_call {
                        Some(off) if off >= before && self.code.len() == off + 2 => {
                            self.code[off] = Opcode::TailCall as u8;
                            true
                        }
                        _ => false,
                    };
                    if !direct_tail_call {
                        self.emit_copy_value();
                        self.emit_opcode(Opcode::Return);
                    }
                } else {
                    self.emit_opcode(Opcode::LoadConst);
                    let null_idx = self.add_constant(Constant::Null);
                    self.emit_u16(null_idx);
                    self.emit_opcode(Opcode::Return);
                }
            }

            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.generate_expression(condition);

                // Jump to else if false
                self.emit_opcode(Opcode::JumpIfFalse);
                let else_jump = self.current_offset();
                self.emit_i32(0); // Placeholder

                // Then branch
                self.push_scope();
                self.generate_block(then_branch);
                self.pop_scope();

                if let Some(else_block) = else_branch {
                    // Jump over else
                    self.emit_opcode(Opcode::Jump);
                    let end_jump = self.current_offset();
                    self.emit_i32(0);

                    // Patch else jump
                    self.patch_jump(else_jump, self.current_offset());

                    // Else branch
                    self.push_scope();
                    self.generate_block(else_block);
                    self.pop_scope();

                    // Patch end jump
                    self.patch_jump(end_jump, self.current_offset());
                } else {
                    self.patch_jump(else_jump, self.current_offset());
                }
            }

            StatementKind::While { condition, body } => {
                let loop_start = self.current_offset();

                // Enter loop context (for while, continue goes to condition check)
                self.loop_stack.push(LoopContext {
                    start_offset: loop_start,
                    continue_target: Some(loop_start),
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                });

                self.generate_expression(condition);

                // Jump to end if false
                self.emit_opcode(Opcode::JumpIfFalse);
                let end_jump = self.current_offset();
                self.emit_i32(0);

                // Body
                self.push_scope();
                self.generate_block(body);
                self.pop_scope();

                // Jump back to condition
                self.emit_jump_to(loop_start);

                // Patch end jump
                self.patch_jump(end_jump, self.current_offset());

                // Patch break statements
                let loop_ctx = self
                    .loop_stack
                    .pop()
                    .expect("loop stack should have context");
                for break_offset in loop_ctx.break_patches {
                    self.patch_jump(break_offset, self.current_offset());
                }
            }

            StatementKind::For {
                variable,
                iterable,
                body,
            } => {
                // For loops over arrays are compiled as:
                // let __arr = iterable
                // let __idx = 0
                // while __idx < len(__arr) {
                //     let variable = __arr[__idx]
                //     body
                //     __idx = __idx + 1
                // }

                self.push_scope();

                // Built-in ranges are compiler-private nominal values. Lower
                // them as counted loops so a stored range does not fall
                // through to the array opcodes, while a user `struct Range`
                // remains distinguishable by its checked type.
                let iterates_range = self
                    .sema
                    .expr_types
                    .get(&iterable.id)
                    .is_some_and(Type::is_builtin_range);
                if iterates_range || matches!(&iterable.kind, ExpressionKind::Range { .. }) {
                    self.generate_range_loop(variable, iterable, body);
                    self.pop_scope();
                    self.record_line_info(start_offset, line, column);
                    return;
                }

                // Strings iterate over Unicode scalar values, not UTF-8 bytes.
                // `len(string)` intentionally remains byte-based, so use the
                // existing `str_char_code` syscall as the loop bound instead
                // of ArrayLen + ArrayGet (which would otherwise run past the
                // scalar count for multi-byte strings).
                let iterates_any =
                    matches!(self.sema.expr_types.get(&iterable.id), Some(Type::Any));
                let mut preloaded_iterable_slot = None;
                let mut dynamic_string_exit_jump = None;
                let iterates_string =
                    matches!(self.sema.expr_types.get(&iterable.id), Some(Type::String))
                        || self.expr_type_name(iterable).as_deref() == Some("string");
                if iterates_string || iterates_any {
                    self.generate_expression(iterable);
                    let string_slot = self.define_local(&format!("__str_{}", self.next_local));
                    self.emit_opcode(Opcode::StoreLocal);
                    self.emit_u16(string_slot);

                    // An erased value may be either a string or an array /
                    // tuple. Keep the value in one local and select the
                    // Unicode-scalar path only after checking its run-time
                    // outer type; the fallback is the descriptor-aware
                    // aggregate path below.
                    let dynamic_fallback_jump = if iterates_any {
                        self.emit_opcode(Opcode::LoadLocal);
                        self.emit_u16(string_slot);
                        self.emit_opcode(Opcode::TypeIs);
                        self.emit_u8(4); // string
                        self.emit_opcode(Opcode::JumpIfFalse);
                        let jump = self.current_offset();
                        self.emit_i32(0);
                        Some(jump)
                    } else {
                        None
                    };

                    let zero_idx = self.add_constant(Constant::Int(0));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(zero_idx);
                    let idx_slot = self.define_local(&format!("__str_idx_{}", self.next_local));
                    self.emit_opcode(Opcode::StoreLocal);
                    self.emit_u16(idx_slot);

                    let var_slot = self.define_local(variable);
                    let loop_start = self.current_offset();

                    self.emit_opcode(Opcode::LoadLocal);
                    self.emit_u16(string_slot);
                    self.emit_opcode(Opcode::LoadLocal);
                    self.emit_u16(idx_slot);
                    self.emit_opcode(Opcode::Syscall);
                    self.emit_u8(30); // str_char_code(string, scalar_index)
                    self.emit_opcode(Opcode::StoreLocal);
                    self.emit_u16(var_slot);

                    self.emit_opcode(Opcode::LoadLocal);
                    self.emit_u16(var_slot);
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(zero_idx);
                    self.emit_opcode(Opcode::IGe);

                    self.emit_opcode(Opcode::JumpIfFalse);
                    let exit_jump = self.current_offset();
                    self.emit_i32(0);

                    self.loop_stack.push(LoopContext {
                        start_offset: loop_start,
                        continue_target: None,
                        break_patches: Vec::new(),
                        continue_patches: Vec::new(),
                    });
                    self.generate_block(body);

                    let increment_start = self.current_offset();
                    let continue_patches: Vec<usize> = self
                        .loop_stack
                        .last()
                        .map(|ctx| ctx.continue_patches.clone())
                        .unwrap_or_default();
                    for cont_offset in continue_patches {
                        self.patch_jump(cont_offset, increment_start);
                    }

                    self.emit_opcode(Opcode::LoadLocal);
                    self.emit_u16(idx_slot);
                    let one_idx = self.add_constant(Constant::Int(1));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(one_idx);
                    self.emit_opcode(Opcode::IAdd);
                    self.emit_opcode(Opcode::StoreLocal);
                    self.emit_u16(idx_slot);

                    self.emit_jump_to(loop_start);

                    let string_exit_target = self.current_offset();
                    self.patch_jump(exit_jump, string_exit_target);
                    let loop_ctx = self
                        .loop_stack
                        .pop()
                        .expect("string loop stack should have context");
                    dynamic_string_exit_jump = if iterates_any {
                        self.emit_opcode(Opcode::Jump);
                        let jump = self.current_offset();
                        self.emit_i32(0);
                        Some(jump)
                    } else {
                        None
                    };
                    for break_offset in loop_ctx.break_patches {
                        self.patch_jump(break_offset, string_exit_target);
                    }
                    if let Some(jump) = dynamic_fallback_jump {
                        self.patch_jump(jump, self.current_offset());
                        preloaded_iterable_slot = Some(string_slot);
                        // The string sentinel and string-path breaks both
                        // leave the complete `for` statement, skipping the
                        // aggregate fallback emitted below.
                    } else {
                        self.pop_scope();
                        self.record_line_info(start_offset, line, column);
                        return;
                    }
                }

                // Evaluate iterable and store in hidden local __arr
                let arr_slot = match preloaded_iterable_slot {
                    Some(slot) => slot,
                    None => {
                        self.generate_expression(iterable);
                        let slot = self.define_local(&format!("__arr_{}", self.next_local));
                        self.emit_opcode(Opcode::StoreLocal);
                        self.emit_u16(slot);
                        slot
                    }
                };

                // Initialize index to 0
                let zero_idx = self.add_constant(Constant::Int(0));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(zero_idx);
                let idx_slot = self.define_local(&format!("__idx_{}", self.next_local));
                self.emit_opcode(Opcode::StoreLocal);
                self.emit_u16(idx_slot);

                // Loop start: check __idx < len(__arr)
                let loop_start = self.current_offset();

                // Load index
                self.emit_opcode(Opcode::LoadLocal);
                self.emit_u16(idx_slot);

                // Load array and get length
                self.emit_opcode(Opcode::LoadLocal);
                self.emit_u16(arr_slot);
                self.emit_opcode(Opcode::ArrayLen);

                // Compare idx < len
                self.emit_opcode(Opcode::Lt);

                // Jump to end if false
                self.emit_opcode(Opcode::JumpIfFalse);
                let exit_jump = self.current_offset();
                self.emit_i32(0); // Placeholder

                // Get element: __arr[__idx]
                self.emit_opcode(Opcode::LoadLocal);
                self.emit_u16(arr_slot);
                self.emit_opcode(Opcode::LoadLocal);
                self.emit_u16(idx_slot);
                self.emit_opcode(Opcode::ArrayGet);
                self.emit_copy_value();

                // Store in loop variable
                let var_slot = self.define_local(variable);
                self.emit_opcode(Opcode::StoreLocal);
                self.emit_u16(var_slot);

                // Push loop context with None for continue_target - we'll patch later
                self.loop_stack.push(LoopContext {
                    start_offset: loop_start,
                    continue_target: None, // Will be patched after body
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                });

                // Execute body
                self.generate_block(body);

                // Now patch all continue jumps to point here (the increment section)
                let increment_start = self.current_offset();
                let continue_patches: Vec<usize> = self
                    .loop_stack
                    .last()
                    .map(|ctx| ctx.continue_patches.clone())
                    .unwrap_or_default();
                for cont_offset in continue_patches {
                    self.patch_jump(cont_offset, increment_start);
                }

                // Increment index: __idx = __idx + 1
                self.emit_opcode(Opcode::LoadLocal);
                self.emit_u16(idx_slot);
                let one_idx = self.add_constant(Constant::Int(1));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(one_idx);
                self.emit_opcode(Opcode::IAdd);
                self.emit_opcode(Opcode::StoreLocal);
                self.emit_u16(idx_slot);

                // Jump back to loop start
                self.emit_jump_to(loop_start);

                // Patch exit jump
                self.patch_jump(exit_jump, self.current_offset());

                let loop_ctx = self
                    .loop_stack
                    .pop()
                    .expect("loop stack should have context");
                for break_offset in loop_ctx.break_patches {
                    self.patch_jump(break_offset, self.current_offset());
                }
                if let Some(exit_jump) = dynamic_string_exit_jump {
                    self.patch_jump(exit_jump, self.current_offset());
                }

                self.pop_scope();
            }

            StatementKind::Loop { body } => {
                let loop_start = self.current_offset();

                self.loop_stack.push(LoopContext {
                    start_offset: loop_start,
                    continue_target: Some(loop_start),
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                });

                self.push_scope();
                self.generate_block(body);
                self.pop_scope();

                // Jump back
                self.emit_jump_to(loop_start);

                let loop_ctx = self
                    .loop_stack
                    .pop()
                    .expect("loop stack should have context");
                for break_offset in loop_ctx.break_patches {
                    self.patch_jump(break_offset, self.current_offset());
                }
            }

            StatementKind::Break(value) => {
                // Loops are statement-valued: evaluate a break expression for
                // its side effects, then discard any value before jumping out.
                if let Some(value) = value {
                    self.generate_expression(value);
                    if !matches!(self.sema.expr_types.get(&value.id), Some(Type::Void)) {
                        self.emit_opcode(Opcode::Pop);
                    }
                }
                self.emit_opcode(Opcode::Jump);
                let break_offset = self.current_offset();
                self.emit_i32(0);

                if let Some(loop_ctx) = self.loop_stack.last_mut() {
                    loop_ctx.break_patches.push(break_offset);
                }
            }

            StatementKind::Continue => {
                self.emit_opcode(Opcode::Jump);
                let jump_offset = self.current_offset();
                self.emit_i32(0); // Placeholder

                if let Some(loop_ctx) = self.loop_stack.last_mut() {
                    if let Some(continue_target) = loop_ctx.continue_target {
                        // Direct jump - patch immediately
                        self.patch_jump(jump_offset, continue_target);
                    } else {
                        // Deferred patch - will be patched when we know the target
                        loop_ctx.continue_patches.push(jump_offset);
                    }
                }
            }

            StatementKind::Block(block) => {
                self.push_scope();
                self.generate_block(block);
                self.pop_scope();
            }

            // Type declarations don't generate code
            StatementKind::StructDecl { name, methods, .. } => {
                // Generate code for each method as a function
                // Methods are stored with mangled names: StructName_methodName
                for method in methods {
                    if let StatementKind::FnDecl {
                        name: method_name,
                        params,
                        return_type,
                        body,
                        ..
                    } = &method.kind
                    {
                        let mangled_name = format!("{}_{}", name, method_name);

                        // Record function start (updating the Pass 1 entry if present)
                        let func_offset = self.current_offset();
                        let func_idx = if let Some(idx) = self
                            .functions
                            .iter()
                            .position(|f| f.name == mangled_name && f.code_offset == 0)
                        {
                            self.functions[idx].code_offset = func_offset;
                            idx
                        } else {
                            self.functions.push(FunctionInfo {
                                name: mangled_name.clone(),
                                code_offset: func_offset,
                                param_count: params.len() as u8,
                                local_count: 0,
                            });
                            self.functions.len() - 1
                        };

                        self.debug_info
                            .add_function_symbol(func_offset as u32, mangled_name.clone());

                        // Store the struct method mapping
                        self.struct_methods
                            .entry(name.clone())
                            .or_default()
                            .insert(method_name.clone(), func_offset);

                        // Push scope for method body (including transitive global captures)
                        let captures = self
                            .function_global_captures
                            .get(&mangled_name)
                            .cloned()
                            .unwrap_or_default();
                        let expected_return =
                            self.interface_adapted_type_expr(return_type.as_ref(), Some(name));
                        let prev_frame = self.enter_frame(captures, expected_return);

                        // Add parameters as locals (self is first parameter)
                        for param in params {
                            self.define_local(&param.name);
                        }

                        // Generate method body
                        let has_tail_return = self.generate_function_body(body);

                        // Ensure effect-only methods still return the ABI null.
                        if !has_tail_return {
                            let null_idx = self.add_constant(Constant::Null);
                            self.emit_opcode(Opcode::LoadConst);
                            self.emit_u16(null_idx);
                            self.emit_opcode(Opcode::Return);
                        }

                        self.functions[func_idx].local_count = self.next_local;

                        // Restore frame state
                        self.leave_frame(prev_frame);
                    }
                }
            }
            StatementKind::ImplDecl {
                type_name, methods, ..
            } => {
                let owner = self.canonical_impl_owner(type_name);
                // Generate code for each method in the impl block
                // Methods are stored with mangled names: TypeName_methodName
                for method in methods {
                    if let StatementKind::FnDecl {
                        name: method_name,
                        params,
                        return_type,
                        body,
                        ..
                    } = &method.kind
                    {
                        let mangled_name = format!("{}_{}", owner, method_name);

                        // Find the function index and update its code offset
                        let func_offset = self.current_offset();
                        let Some(func_idx) =
                            self.functions.iter().position(|f| f.name == mangled_name)
                        else {
                            self.errors.push(CodegenError::GenericError {
                                message: format!(
                                    "Method function '{}' not found (nested impl blocks are not supported)",
                                    mangled_name
                                ),
                            });
                            continue;
                        };
                        self.functions[func_idx].code_offset = func_offset;
                        self.debug_info
                            .add_function_symbol(func_offset as u32, mangled_name.clone());

                        // Store the struct method mapping for method dispatch
                        self.struct_methods
                            .entry(owner.clone())
                            .or_default()
                            .insert(method_name.clone(), func_offset);

                        // Push scope for method body (including transitive global captures)
                        let captures = self
                            .function_global_captures
                            .get(&mangled_name)
                            .cloned()
                            .unwrap_or_default();
                        let expected_return =
                            self.interface_adapted_type_expr(return_type.as_ref(), Some(&owner));
                        let prev_frame = self.enter_frame(captures, expected_return);

                        // Add parameters as locals (self is first parameter if present)
                        for param in params {
                            self.define_local(&param.name);
                            // Track self parameter's type for method dispatch within impl methods
                            if param.name == "self" {
                                self.define_local_type("self", &owner);
                                self.define_local_type("this", &owner);
                            }
                        }

                        // Generate method body
                        let has_tail_return = self.generate_function_body(body);

                        // Ensure effect-only methods still return the ABI null.
                        if !has_tail_return {
                            let null_idx = self.add_constant(Constant::Null);
                            self.emit_opcode(Opcode::LoadConst);
                            self.emit_u16(null_idx);
                            self.emit_opcode(Opcode::Return);
                        }

                        // Record local count
                        self.functions[func_idx].local_count = self.next_local;

                        // Restore frame state
                        self.leave_frame(prev_frame);
                    }
                }
            }

            StatementKind::ClassDecl { name, methods, .. } => {
                // Emit each class method as a function and register it in the
                // class's OWN method table. Inherited methods are resolved (and
                // overridden) at instance-construction time via `class_parents`,
                // so dispatch stays dynamic (method-as-field) and virtual
                // dispatch works: `self.m()` inside an inherited method reads the
                // concrete instance's field, hitting the subclass override.
                let prev_class = self.current_class_name.take();
                self.current_class_name = Some(name.clone());
                for method in methods {
                    if let StatementKind::FnDecl {
                        name: method_name,
                        params,
                        return_type,
                        body,
                        ..
                    } = &method.kind
                    {
                        let mangled_name = format!("{}_{}", name, method_name);

                        let func_offset = self.current_offset();
                        // Update the Pass 1 entry when present so forward and
                        // closure patches resolve to this offset; push only for
                        // nested class declarations inside blocks.
                        let func_idx = if let Some(idx) = self
                            .functions
                            .iter()
                            .position(|f| f.name == mangled_name && f.code_offset == 0)
                        {
                            self.functions[idx].code_offset = func_offset;
                            idx
                        } else {
                            self.functions.push(FunctionInfo {
                                name: mangled_name.clone(),
                                code_offset: func_offset,
                                param_count: params.len() as u8,
                                local_count: 0,
                            });
                            self.functions.len() - 1
                        };
                        self.debug_info
                            .add_function_symbol(func_offset as u32, mangled_name.clone());

                        // Register in the class's own method table (used to build
                        // the resolved set attached to each instance).
                        self.struct_methods
                            .entry(name.clone())
                            .or_default()
                            .insert(method_name.clone(), func_offset);

                        // Fresh local frame for the method body (including
                        // transitive global captures, e.g. reactive runtime hooks).
                        let captures = self
                            .function_global_captures
                            .get(&mangled_name)
                            .cloned()
                            .unwrap_or_default();
                        let expected_return = self.interface_type_expr(return_type.as_ref());
                        let prev_frame = self.enter_frame(captures, expected_return);

                        for param in params {
                            self.define_local(&param.name);
                            if param.name == "self" {
                                self.define_local_type("self", name);
                                self.define_local_type("this", name);
                            }
                        }

                        let has_tail_return = self.generate_function_body(body);

                        // Effect-only methods fall through to the ABI null.
                        if !has_tail_return {
                            let null_idx = self.add_constant(Constant::Null);
                            self.emit_opcode(Opcode::LoadConst);
                            self.emit_u16(null_idx);
                            self.emit_opcode(Opcode::Return);
                        }

                        self.functions[func_idx].local_count = self.next_local;

                        self.leave_frame(prev_frame);
                    }
                }
                self.current_class_name = prev_class;
            }
            StatementKind::ExternFn { .. }
            | StatementKind::EnumDecl { .. }
            | StatementKind::InterfaceDecl { .. }
            | StatementKind::TypeAlias { .. }
            | StatementKind::Import { .. }
            | StatementKind::Use { .. }
            | StatementKind::TraitDecl { .. } => {}
        }

        // Record debug line info for this statement
        self.record_line_info(start_offset, line, column);
    }

    pub(super) fn generate_block(&mut self, block: &Block) {
        for stmt in &block.statements {
            self.generate_statement(stmt);
        }
    }

    /// Generate a function body, preserving the value of a trailing expression.
    ///
    /// Blocks used as expressions already have this behavior in
    /// [`generate_expression`], but function bodies are represented as a list
    /// of statements.  Treating every statement as an effect (the old behavior)
    /// discarded a final `match`, `if` expression, or call before the function's
    /// implicit null return ran.  The checker records `Void` for effect-only
    /// builtins such as `println`; those remain discard-only and fall through to
    /// the ABI's null return.
    ///
    /// The return value indicates whether this body has a value-producing tail
    /// or a control-flow shape with no fall-through.  Explicit returns and
    /// fully-returning branches therefore do not receive a second unreachable
    /// return, while partial/effect-only bodies retain the ABI null fallback.
    pub(super) fn generate_function_body(&mut self, block: &Block) -> bool {
        let Some((last, preceding)) = block.statements.split_last() else {
            return false;
        };

        for stmt in preceding {
            self.generate_statement(stmt);
        }

        let StatementKind::Expression(expr) = &last.kind else {
            let terminates = Self::statement_always_terminates(last);
            self.generate_statement(last);
            return terminates;
        };

        let before = self.code.len();
        let expected = self.current_return_type.clone();
        self.generate_expression_as(expr, expected.as_ref());

        if matches!(self.sema.expr_types.get(&expr.id), Some(Type::Void)) {
            self.emit_opcode(Opcode::Pop);
            return false;
        }

        // Preserve tail calls only when the callee's own return boundary will
        // provide the struct copy. Other implicit return expressions must copy
        // before returning, including a local struct identifier.
        let direct_tail_call = match self.trailing_call {
            Some(off) if off >= before && self.code.len() == off + 2 => {
                self.code[off] = Opcode::TailCall as u8;
                true
            }
            _ => false,
        };
        if !direct_tail_call {
            self.emit_copy_value();
            self.emit_opcode(Opcode::Return);
        }
        true
    }

    pub(super) fn has_declared_function(&self, name: &str) -> bool {
        self.functions.iter().any(|function| function.name == name)
            || self.extern_fns.contains_key(name)
    }

    /// Whether a statement has no fall-through path at the bytecode level.
    ///
    /// This is deliberately conservative: loops may contain a break, and
    /// expression statements may only return from an expression's internal
    /// branch.  Recognizing explicit returns and fully-returning if/block
    /// structures is enough to avoid appending an unreachable second return
    /// while retaining the null fallback for all other bodies.
    pub(super) fn statement_always_terminates(stmt: &Statement) -> bool {
        match &stmt.kind {
            StatementKind::Return(_) => true,
            StatementKind::Block(block) => Self::block_always_terminates(block),
            StatementKind::If {
                then_branch,
                else_branch: Some(else_branch),
                ..
            } => {
                Self::block_always_terminates(then_branch)
                    && Self::block_always_terminates(else_branch)
            }
            _ => false,
        }
    }

    pub(super) fn block_always_terminates(block: &Block) -> bool {
        block
            .statements
            .last()
            .is_some_and(Self::statement_always_terminates)
    }

    /// Generate a range loop using integer locals and the same ascending
    /// bounds semantics as the native backend (`i < end`, or `i <= end` for
    /// an inclusive range). Stored ranges are unpacked once before entering
    /// the loop, so body mutations cannot change the iteration bounds.
    pub(super) fn generate_range_loop(
        &mut self,
        variable: &str,
        iterable: &Expression,
        body: &Block,
    ) {
        let (start_slot, end_slot, inclusive_slot) = if let ExpressionKind::Range {
            start,
            end,
            inclusive,
        } = &iterable.kind
        {
            let (Some(start), Some(end)) = (start, end) else {
                self.errors.push(CodegenError::GenericError {
                    message: "Cannot iterate an open-ended range".to_string(),
                });
                return;
            };

            self.generate_expression(start);
            let start_slot = self.define_local(&format!("__range_start_{}", self.next_local));
            self.emit_opcode(Opcode::StoreLocal);
            self.emit_u16(start_slot);

            self.generate_expression(end);
            let end_slot = self.define_local(&format!("__range_end_{}", self.next_local));
            self.emit_opcode(Opcode::StoreLocal);
            self.emit_u16(end_slot);

            let inclusive_idx = self.add_constant(Constant::Bool(*inclusive));
            self.emit_opcode(Opcode::LoadConst);
            self.emit_u16(inclusive_idx);
            let inclusive_slot =
                self.define_local(&format!("__range_inclusive_{}", self.next_local));
            self.emit_opcode(Opcode::StoreLocal);
            self.emit_u16(inclusive_slot);
            (start_slot, end_slot, inclusive_slot)
        } else {
            self.generate_expression(iterable);
            let range_slot = self.define_local(&format!("__range_{}", self.next_local));
            self.emit_opcode(Opcode::StoreLocal);
            self.emit_u16(range_slot);

            let load_field = |generator: &mut Self, field: &str| {
                generator.emit_opcode(Opcode::LoadLocal);
                generator.emit_u16(range_slot);
                let field_idx = generator.add_constant(Constant::String(field.to_string()));
                generator.emit_opcode(Opcode::GetField);
                generator.emit_u16(field_idx);
            };

            load_field(self, "start");
            let start_slot = self.define_local(&format!("__range_start_{}", self.next_local));
            self.emit_opcode(Opcode::StoreLocal);
            self.emit_u16(start_slot);

            load_field(self, "end");
            let end_slot = self.define_local(&format!("__range_end_{}", self.next_local));
            self.emit_opcode(Opcode::StoreLocal);
            self.emit_u16(end_slot);

            load_field(self, "inclusive");
            let inclusive_slot =
                self.define_local(&format!("__range_inclusive_{}", self.next_local));
            self.emit_opcode(Opcode::StoreLocal);
            self.emit_u16(inclusive_slot);
            (start_slot, end_slot, inclusive_slot)
        };

        let counter_slot = self.define_local(variable);
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(start_slot);
        self.emit_opcode(Opcode::StoreLocal);
        self.emit_u16(counter_slot);

        let loop_start = self.current_offset();
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(counter_slot);
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(end_slot);
        self.emit_opcode(Opcode::ILt);
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(counter_slot);
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(end_slot);
        self.emit_opcode(Opcode::IEq);
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(inclusive_slot);
        self.emit_opcode(Opcode::And);
        self.emit_opcode(Opcode::Or);

        self.emit_opcode(Opcode::JumpIfFalse);
        let exit_jump = self.current_offset();
        self.emit_i32(0);

        self.loop_stack.push(LoopContext {
            start_offset: loop_start,
            continue_target: None,
            break_patches: Vec::new(),
            continue_patches: Vec::new(),
        });
        self.generate_block(body);

        let increment_start = self.current_offset();
        let continue_patches: Vec<usize> = self
            .loop_stack
            .last()
            .map(|ctx| ctx.continue_patches.clone())
            .unwrap_or_default();
        for cont_offset in continue_patches {
            self.patch_jump(cont_offset, increment_start);
        }

        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(counter_slot);
        let one_idx = self.add_constant(Constant::Int(1));
        self.emit_opcode(Opcode::LoadConst);
        self.emit_u16(one_idx);
        self.emit_opcode(Opcode::IAdd);
        self.emit_opcode(Opcode::StoreLocal);
        self.emit_u16(counter_slot);

        self.emit_jump_to(loop_start);

        self.patch_jump(exit_jump, self.current_offset());
        let loop_ctx = self
            .loop_stack
            .pop()
            .expect("range loop stack should have context");
        for break_offset in loop_ctx.break_patches {
            self.patch_jump(break_offset, self.current_offset());
        }
    }
}

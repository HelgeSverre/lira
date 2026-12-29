//! Statement, loop, and range lowering.

use super::*;

// ====================================================================== //
// Statements                                                              //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Lower a block in its own scope. Returns true when control flow left the
    /// block (a `return`, `break` or `continue`), so the caller knows not to
    /// append a fall-through jump.
    pub(super) fn lower_block(&mut self, block: &AstBlock) -> CodegenResult<bool> {
        Ok(self.lower_block_value(block, None)?.1)
    }

    /// Lower a block and return the value of its trailing expression, if it has
    /// one, alongside the terminated flag.
    ///
    /// `let status = if c { "yes" } else { "no" }` puts a block in value
    /// position, so the last expression statement in a block is its result.
    pub(super) fn lower_block_value(
        &mut self,
        block: &AstBlock,
        expected: Option<&Type>,
    ) -> CodegenResult<(Option<Value>, bool)> {
        self.push_scope();
        let mut terminated = false;
        let mut value = None;
        let last = block.statements.len().saturating_sub(1);
        for (index, stmt) in block.statements.iter().enumerate() {
            if terminated {
                // Unreachable statements are dropped rather than emitted into a
                // block that is already closed.
                break;
            }
            if index == last {
                if let StatementKind::Expression(expr) = &stmt.kind {
                    value = match expected {
                        Some(expected) => self.lower_expr_typed(expr, expected)?,
                        None => self.lower_expr(expr)?,
                    };
                    terminated = self.terminated;
                    break;
                }
            }
            terminated = self.lower_stmt(stmt)?;
        }
        self.pop_scope();
        Ok((value, terminated))
    }

    pub(super) fn lower_stmt(&mut self, stmt: &Statement) -> CodegenResult<bool> {
        match &stmt.kind {
            StatementKind::VarDecl {
                pattern,
                type_ann,
                initializer,
                ..
            } => {
                let PatternKind::Variable(name) = &pattern.kind else {
                    // `let (a, b) = pair` — the pattern always matches, so bind
                    // it directly rather than routing through a `match`.
                    let Some(init) = initializer else {
                        return Err(CodegenError::unsupported_at(
                            "a destructuring declaration needs an initialiser",
                            &stmt.span,
                        ));
                    };
                    let ty = match type_ann {
                        Some(ann) => self.l.resolve_ann(ann, &HashSet::new())?,
                        None => self.ty_of(init)?,
                    };
                    let value = self.lower_expr_value(init, &ty)?;
                    self.bind_irrefutable(pattern, value, &ty)?;
                    return Ok(false);
                };

                let declared = match type_ann {
                    Some(ann) => Some(self.l.resolve_ann(ann, &HashSet::new())?),
                    None => None,
                };
                let (ty, value) = match initializer {
                    Some(init) => {
                        let ty = match declared.clone() {
                            Some(annotated) => annotated,
                            None => {
                                let inferred = self.ty_of(init)?;
                                if matches!(inferred, Type::Any) {
                                    inferred
                                } else if matches!(init.kind, ExpressionKind::Range { .. }) {
                                    // A range expression has a compiler-private
                                    // native type; do not replace it with the
                                    // checker's source-level `Range` spelling.
                                    inferred
                                } else {
                                    self.l.refined_binding_type(pattern.id).unwrap_or(inferred)
                                }
                            }
                        };
                        let mut value = self.lower_expr_typed(init, &ty)?.ok_or_else(|| {
                            CodegenError::unsupported_at(
                                format!("`{}` is initialised with a value of type `void`", name),
                                &stmt.span,
                            )
                        })?;
                        if matches!(ty, Type::Any) && matches!(self.ty_of(init)?, Type::Any) {
                            value = self.copy_any_boundary(value)?;
                        }
                        (ty, Some(value))
                    }
                    None => {
                        let ty = declared.ok_or_else(|| {
                            CodegenError::unsupported_at(
                                format!("`{}` needs a type annotation or an initialiser", name),
                                &stmt.span,
                            )
                        })?;
                        (ty, None)
                    }
                };

                // At the top level the name already has a global cell; inside a
                // function it becomes an SSA variable.
                if self.scopes.len() == 1 && self.l.globals.contains_key(name) {
                    let global = self.l.globals[name].clone();
                    if let Some(value) = value {
                        self.store_global(&global, value)?;
                    }
                } else {
                    self.declare_local(name, ty, value)?;
                }
                Ok(false)
            }

            StatementKind::ConstDecl {
                name, initializer, ..
            } => {
                let ty = self.ty_of(initializer)?;
                let value = self.lower_expr_typed(initializer, &ty)?.ok_or_else(|| {
                    CodegenError::unsupported_at("a constant cannot be `void`", &stmt.span)
                })?;
                if self.scopes.len() == 1 && self.l.globals.contains_key(name) {
                    let global = self.l.globals[name].clone();
                    self.store_global(&global, value)?;
                } else {
                    self.declare_local(name, ty, Some(value))?;
                }
                Ok(false)
            }

            StatementKind::Expression(expr) => {
                self.lower_expr_discard(expr)?;
                // An expression statement can end the block: a `select` whose
                // every arm returns, or a block expression containing a
                // `return`. Reporting otherwise would keep emitting into a
                // block that already has a terminator.
                Ok(self.terminated)
            }

            StatementKind::Return(value) => {
                match value {
                    Some(expr) => {
                        let ret_ty = self.return_ty.clone();
                        let mut value = self.lower_expr_typed(expr, &ret_ty)?;
                        if matches!(ret_ty, Type::Any) && matches!(self.ty_of(expr)?, Type::Any) {
                            if let Some(raw) = value {
                                value = Some(self.copy_any_boundary(raw)?);
                            }
                        }
                        match value {
                            Some(value) => {
                                self.builder.ins().return_(&[value]);
                                self.terminated = true;
                            }
                            None => {
                                self.builder.ins().return_(&[]);
                                self.terminated = true;
                            }
                        }
                    }
                    None => {
                        if matches!(self.return_ty, Type::Any) {
                            let null = self.call_rt_value("lira_rt_any_null", &[])?;
                            self.builder.ins().return_(&[null]);
                        } else {
                            self.builder.ins().return_(&[]);
                        }
                        self.terminated = true;
                    }
                }
                Ok(true)
            }

            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.lower_if(condition, then_branch, else_branch.as_ref()),

            StatementKind::While { condition, body } => {
                let header = self.builder.create_block();
                let body_block = self.builder.create_block();
                let exit = self.builder.create_block();

                self.jump_to(header, &[]);
                self.goto(header);
                let cond = self.lower_condition(condition)?;
                self.builder.ins().brif(cond, body_block, &[], exit, &[]);

                self.goto(body_block);
                self.loops.push(LoopFrame {
                    continue_to: header,
                    exit,
                    exit_used: true, // the loop's own exit edge always reaches it
                });
                let terminated = self.lower_block(body)?;
                self.loops.pop();
                if !terminated {
                    self.jump_to(header, &[]);
                }

                self.goto(exit);
                Ok(false)
            }

            StatementKind::Loop { body } => {
                let header = self.builder.create_block();
                let exit = self.builder.create_block();

                self.jump_to(header, &[]);
                self.goto(header);
                self.loops.push(LoopFrame {
                    continue_to: header,
                    exit,
                    exit_used: false,
                });
                let terminated = self.lower_block(body)?;
                let frame = self.loops.pop().expect("frame pushed above");
                if !terminated {
                    self.jump_to(header, &[]);
                }

                self.goto(exit);
                if !frame.exit_used {
                    // `loop { }` with no `break` never falls out. The block still
                    // has to be filled for the builder to finalise cleanly.
                    self.builder.ins().trap(unreachable_trap());
                    self.terminated = true;
                    return Ok(true);
                }
                Ok(false)
            }

            StatementKind::For {
                variable,
                iterable,
                body,
            } => self.lower_for(variable, iterable, body, &stmt.span),

            StatementKind::Break(value) => {
                // Loops are statement-valued in the native backend (as they
                // are in the bytecode implementation), so a break value is
                // evaluated for its side effects and then discarded.  It is
                // important to lower it before closing the current block:
                // expressions such as `break println("done")` must run once.
                if let Some(value) = value {
                    self.lower_expr_discard(value)?;
                }
                let frame = self.loops.last_mut().ok_or_else(|| {
                    CodegenError::unsupported_at("`break` outside of a loop", &stmt.span)
                })?;
                frame.exit_used = true;
                let exit = frame.exit;
                self.jump_to(exit, &[]);
                Ok(true)
            }

            StatementKind::Continue => {
                let target = self
                    .loops
                    .last()
                    .ok_or_else(|| {
                        CodegenError::unsupported_at("`continue` outside of a loop", &stmt.span)
                    })?
                    .continue_to;
                self.jump_to(target, &[]);
                Ok(true)
            }

            StatementKind::Block(block) => self.lower_block(block),

            // Declarations were handled by the collection passes.
            _ if is_declaration(stmt) => Ok(false),

            other => Err(CodegenError::unsupported_at(
                format!(
                    "{} is not lowered by the native backend yet",
                    describe(other)
                ),
                &stmt.span,
            )),
        }
    }

    pub(super) fn lower_if(
        &mut self,
        condition: &Expression,
        then_branch: &AstBlock,
        else_branch: Option<&AstBlock>,
    ) -> CodegenResult<bool> {
        let cond = self.lower_condition(condition)?;
        let then_block = self.builder.create_block();
        let else_block = self.builder.create_block();
        self.builder
            .ins()
            .brif(cond, then_block, &[], else_block, &[]);

        // The merge block is created on demand: when both arms return, there is
        // no fall-through path and an empty block would never be filled.
        let mut merge: Option<Block> = None;

        self.goto(then_block);
        if !self.lower_block(then_branch)? {
            let target = *merge.get_or_insert_with(|| self.builder.create_block());
            self.jump_to(target, &[]);
        }

        self.goto(else_block);
        let else_terminated = match else_branch {
            Some(block) => self.lower_block(block)?,
            None => false,
        };
        if !else_terminated {
            let target = *merge.get_or_insert_with(|| self.builder.create_block());
            self.jump_to(target, &[]);
        }

        match merge {
            Some(merge) => {
                self.goto(merge);
                Ok(false)
            }
            None => Ok(true),
        }
    }

    /// `for x in ...` over an array, or over a `a..b` range written inline.
    pub(super) fn lower_for(
        &mut self,
        variable: &str,
        iterable: &Expression,
        body: &AstBlock,
        span: &Span,
    ) -> CodegenResult<bool> {
        if let ExpressionKind::Range {
            start,
            end,
            inclusive,
        } = &iterable.kind
        {
            let (Some(start), Some(end)) = (start, end) else {
                return Err(CodegenError::unsupported_at(
                    "an open-ended range cannot be iterated",
                    span,
                ));
            };
            let start = self.lower_expr_value(start, &Type::Int)?;
            let end = self.lower_expr_value(end, &Type::Int)?;
            return self.lower_counted_loop(variable, start, end, *inclusive, body);
        }

        let iter_ty = self.ty_of(iterable)?;

        // Strings iterate over Unicode scalar values.  The runtime helper
        // returns the scalar at a scalar index and -1 at end-of-string, so we
        // must not use `str_len` here: the native string length is a byte
        // count, while the VM and the language count UTF-8 scalars.
        if matches!(iter_ty, Type::String) {
            let string = self.lower_expr_value(iterable, &iter_ty)?;
            return self.lower_string_loop(variable, string, body);
        }

        // A range that reached here through a variable rather than written
        // inline still iterates; read its bounds back out of the object.
        if matches!(&iter_ty, Type::Struct(name) if name == layout::RANGE_TYPE) {
            let range = self.lower_expr_value(iterable, &iter_ty)?;
            let layout = self.range_layout(span)?;
            let start = self.load_at(range, layout.0, &Type::Int)?;
            let end = self.load_at(range, layout.1, &Type::Int)?;
            let inclusive = self.load_at(range, layout.2, &Type::Bool)?;
            return self.lower_dynamic_range_loop(variable, start, end, inclusive, body);
        }

        if matches!(iter_ty, Type::Any) {
            let value = self.lower_expr_value(iterable, &Type::Any)?;
            return self.lower_any_loop(variable, value, body);
        }

        if let Type::Tuple(elements) = iter_ty.clone() {
            // A heterogeneous tuple must not be read through one guessed slot
            // type. Box it once with its complete tuple descriptor and let the
            // Any runtime decode each position independently.
            if elements.is_empty() || elements.windows(2).any(|pair| pair[0] != pair[1]) {
                let tuple = self.lower_expr_value(iterable, &iter_ty)?;
                let boxed = self.box_any(tuple, &iter_ty, span)?;
                return self.lower_any_loop(variable, boxed, body);
            }
            let element_ty = elements.first().cloned().unwrap_or(Type::Any);
            let tuple = self.lower_expr_value(iterable, &iter_ty)?;
            return self.lower_indexed_loop(variable, tuple, element_ty, body);
        }

        let Type::Array(element_ty) = iter_ty.clone() else {
            return Err(CodegenError::unsupported_at(
                format!(
                    "cannot iterate a value of type `{}`; expected an array, string, tuple, or range",
                    iter_ty.display_name()
                ),
                span,
            ));
        };
        // A still-unconstrained empty array has no element representation to
        // observe. Use `int` for the dead loop variable so the loop can be
        // emitted; a preceding `push` refines the binding in the checker and
        // therefore never reaches this path.
        let element_ty = if matches!(element_ty.as_ref(), Type::Unknown | Type::TypeVar(_)) {
            Type::Int
        } else {
            *element_ty
        };
        let array = self.lower_expr_value(iterable, &iter_ty)?;
        self.lower_indexed_loop(variable, array, element_ty, body)
    }

    /// Lower a statically represented array or homogeneous tuple. Both use
    /// the same uniform slot ABI, but the tuple path is only selected after
    /// checker/codegen has proved one element type for every slot.
    pub(super) fn lower_indexed_loop(
        &mut self,
        variable: &str,
        array: Value,
        element_ty: Type,
        body: &AstBlock,
    ) -> CodegenResult<bool> {
        let len = self.call_rt_value("lira_rt_array_len", &[array])?;
        let zero = self.builder.ins().iconst(types::I64, 0);

        self.push_scope();
        let index = self.declare_local("__lira_index", Type::Int, Some(zero))?;
        let element = self.declare_local(variable, element_ty.clone(), None)?;

        let header = self.builder.create_block();
        let body_block = self.builder.create_block();
        let step = self.builder.create_block();
        let exit = self.builder.create_block();

        self.jump_to(header, &[]);
        self.goto(header);
        let current = self.builder.use_var(index);
        let more = self.builder.ins().icmp(IntCC::SignedLessThan, current, len);
        self.builder.ins().brif(more, body_block, &[], exit, &[]);

        self.goto(body_block);
        let current = self.builder.use_var(index);
        let slot = self.call_rt_value("lira_rt_array_get", &[array, current])?;
        let value = self.slot_to_value(slot, &element_ty)?;
        let value = self.copy_value_boundary(value, &element_ty)?;
        self.builder.def_var(element, value);

        self.loops.push(LoopFrame {
            continue_to: step,
            exit,
            exit_used: true,
        });
        let terminated = self.lower_block(body)?;
        self.loops.pop();
        if !terminated {
            self.jump_to(step, &[]);
        }

        self.goto(step);
        let current = self.builder.use_var(index);
        let next = self.builder.ins().iadd_imm_s(current, 1);
        self.builder.def_var(index, next);
        self.jump_to(header, &[]);

        self.goto(exit);
        self.pop_scope();
        Ok(false)
    }

    /// Lower an erased `any` iterable. Strings use scalar-indexed decoding;
    /// arrays and tuples use their exact descriptor through `any_array_at`.
    /// The initial type checks prevent scalar/object pointers from being
    /// reinterpreted as aggregate storage and make invalid iteration fail at
    /// the runtime boundary with the native runtime's deterministic panic.
    pub(super) fn lower_any_loop(
        &mut self,
        variable: &str,
        value: Value,
        body: &AstBlock,
    ) -> CodegenResult<bool> {
        self.push_scope();
        let mode = self.declare_local("__lira_any_mode", Type::Bool, None)?;
        let zero_index = self.builder.ins().iconst(types::I64, 0);
        let index = self.declare_local("__lira_any_index", Type::Int, Some(zero_index))?;
        let element = self.declare_local(variable, Type::Any, None)?;

        let string_kind = self
            .builder
            .ins()
            .iconst(types::I64, RuntimeKind::String as i64);
        let is_string = self.call_rt_value("lira_rt_any_is", &[value, string_kind])?;
        let string_path = self.builder.create_block();
        let aggregate_check = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_string, string_path, &[], aggregate_check, &[]);

        self.goto(aggregate_check);
        let array_kind = self
            .builder
            .ins()
            .iconst(types::I64, RuntimeKind::Array as i64);
        let is_array = self.call_rt_value("lira_rt_any_is", &[value, array_kind])?;
        let tuple_kind = self
            .builder
            .ins()
            .iconst(types::I64, RuntimeKind::Tuple as i64);
        let is_tuple = self.call_rt_value("lira_rt_any_is", &[value, tuple_kind])?;
        let is_aggregate = self.builder.ins().bor(is_array, is_tuple);
        let aggregate_path = self.builder.create_block();
        let invalid_path = self.builder.create_block();
        let header = self.builder.create_block();
        let string_header = self.builder.create_block();
        let string_element = self.builder.create_block();
        let aggregate_header = self.builder.create_block();
        let aggregate_element = self.builder.create_block();
        let body_block = self.builder.create_block();
        let step = self.builder.create_block();
        let exit = self.builder.create_block();
        self.builder
            .append_block_param(body_block, self.pointer_ty());
        self.builder
            .ins()
            .brif(is_aggregate, aggregate_path, &[], invalid_path, &[]);

        self.goto(invalid_path);
        let message = self.string_constant(
            "cannot iterate dynamic value; expected an array, string, tuple, or range",
        )?;
        self.call_rt("lira_rt_abort", &[message])?;
        self.builder.ins().trap(unreachable_trap());

        // One loop index and one binder are shared by both run-time shapes.
        // The body receives the correctly boxed value as a block parameter;
        // it therefore never observes a string pointer or an untyped slot.
        self.goto(string_path);
        let string_mode = self.builder.ins().iconst(types::I8, 1);
        self.builder.def_var(mode, string_mode);
        self.jump_to(header, &[]);

        self.goto(aggregate_path);
        let aggregate_mode = self.builder.ins().iconst(types::I8, 0);
        self.builder.def_var(mode, aggregate_mode);
        self.jump_to(header, &[]);
        self.goto(header);
        let mode_value = self.builder.use_var(mode);
        self.builder
            .ins()
            .brif(mode_value, string_header, &[], aggregate_header, &[]);

        self.goto(string_header);
        let string = self.call_rt_value("lira_rt_any_unbox_string", &[value])?;
        let current_index = self.builder.use_var(index);
        let current = self.call_rt_value("lira_rt_str_char_code", &[string, current_index])?;
        let has_character =
            self.builder
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, current, 0);
        self.builder
            .ins()
            .brif(has_character, string_element, &[], exit, &[]);

        self.goto(string_element);
        let boxed = self.call_rt_value("lira_rt_any_box_int", &[current])?;
        self.jump_to(body_block, &[boxed]);

        self.goto(aggregate_header);
        let current_index = self.builder.use_var(index);
        let len = self.call_rt_value("lira_rt_any_len", &[value])?;
        let has_element = self
            .builder
            .ins()
            .icmp(IntCC::SignedLessThan, current_index, len);
        self.builder
            .ins()
            .brif(has_element, aggregate_element, &[], exit, &[]);

        self.goto(aggregate_element);
        let current_index = self.builder.use_var(index);
        let boxed = self.call_rt_value("lira_rt_any_array_at", &[value, current_index])?;
        let boxed = self.copy_any_boundary(boxed)?;
        self.jump_to(body_block, &[boxed]);

        self.goto(body_block);
        let bound = self.builder.block_params(body_block)[0];
        self.builder.def_var(element, bound);
        self.loops.push(LoopFrame {
            continue_to: step,
            exit,
            exit_used: true,
        });
        let terminated = self.lower_block(body)?;
        self.loops.pop();
        if !terminated {
            self.jump_to(step, &[]);
        }

        self.goto(step);
        let current_index = self.builder.use_var(index);
        let next_index = self.builder.ins().iadd_imm_s(current_index, 1);
        self.builder.def_var(index, next_index);
        self.jump_to(header, &[]);

        self.goto(exit);
        self.pop_scope();
        Ok(false)
    }

    /// Lower `for ch in string` using scalar-indexed UTF-8 iteration.
    pub(super) fn lower_string_loop(
        &mut self,
        variable: &str,
        string: Value,
        body: &AstBlock,
    ) -> CodegenResult<bool> {
        self.push_scope();
        let zero = self.builder.ins().iconst(types::I64, 0);
        let index = self.declare_local("__lira_string_index", Type::Int, Some(zero))?;
        let character = self.declare_local(variable, Type::Char, None)?;

        let header = self.builder.create_block();
        let body_block = self.builder.create_block();
        let step = self.builder.create_block();
        let exit = self.builder.create_block();

        self.jump_to(header, &[]);
        self.goto(header);
        let current_index = self.builder.use_var(index);
        let current = self.call_rt_value("lira_rt_str_char_code", &[string, current_index])?;
        self.builder.def_var(character, current);
        let more = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, current, 0);
        self.builder.ins().brif(more, body_block, &[], exit, &[]);

        self.goto(body_block);
        self.loops.push(LoopFrame {
            continue_to: step,
            exit,
            exit_used: true,
        });
        let terminated = self.lower_block(body)?;
        self.loops.pop();
        if !terminated {
            self.jump_to(step, &[]);
        }

        self.goto(step);
        let current_index = self.builder.use_var(index);
        let next_index = self.builder.ins().iadd_imm_s(current_index, 1);
        self.builder.def_var(index, next_index);
        self.jump_to(header, &[]);

        self.goto(exit);
        self.pop_scope();
        Ok(false)
    }

    pub(super) fn lower_counted_loop(
        &mut self,
        variable: &str,
        start: Value,
        end: Value,
        inclusive: bool,
        body: &AstBlock,
    ) -> CodegenResult<bool> {
        self.push_scope();
        let counter = self.declare_local(variable, Type::Int, Some(start))?;

        let header = self.builder.create_block();
        let body_block = self.builder.create_block();
        let step = self.builder.create_block();
        let exit = self.builder.create_block();

        self.jump_to(header, &[]);
        self.goto(header);
        let current = self.builder.use_var(counter);
        let cc = if inclusive {
            IntCC::SignedLessThanOrEqual
        } else {
            IntCC::SignedLessThan
        };
        let more = self.builder.ins().icmp(cc, current, end);
        self.builder.ins().brif(more, body_block, &[], exit, &[]);

        self.goto(body_block);
        self.loops.push(LoopFrame {
            continue_to: step,
            exit,
            exit_used: true,
        });
        let terminated = self.lower_block(body)?;
        self.loops.pop();
        if !terminated {
            self.jump_to(step, &[]);
        }

        self.goto(step);
        let current = self.builder.use_var(counter);
        let next = self.builder.ins().iadd_imm_s(current, 1);
        self.builder.def_var(counter, next);
        self.jump_to(header, &[]);

        self.goto(exit);
        self.pop_scope();
        Ok(false)
    }

    /// Lower an expression that must produce a `bool`.
    pub(super) fn lower_condition(&mut self, expr: &Expression) -> CodegenResult<Value> {
        if matches!(self.ty_of(expr)?, Type::Any) {
            let value = self.lower_expr_value(expr, &Type::Any)?;
            return self.call_rt_value("lira_rt_any_truthy", &[value]);
        }
        self.lower_expr_value(expr, &Type::Bool)
    }
}

/// A short human-readable name for a statement kind, used in error messages.
pub(super) fn describe(kind: &StatementKind) -> &'static str {
    match kind {
        StatementKind::VarDecl { .. } => "this declaration",
        StatementKind::ExternFn { .. } => "`extern fn`",
        StatementKind::Break(_) => "`break`",
        StatementKind::Continue => "`continue`",
        _ => "this statement",
    }
}

pub(super) fn unreachable_trap() -> cranelift_codegen::ir::TrapCode {
    cranelift_codegen::ir::TrapCode::unwrap_user(1)
}

// ====================================================================== //
// Ranges                                                                  //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Byte offsets of the built-in `Range`'s `start`, `end` and `inclusive`
    /// fields.
    pub(super) fn range_layout(&self, span: &Span) -> CodegenResult<(i32, i32, i32)> {
        if !self.l.layouts.range_layout_is_usable() {
            return Err(CodegenError::unsupported_at(
                "the native built-in `Range` layout is unavailable",
                span,
            ));
        }
        let layout = self
            .l
            .layouts
            .structs
            .get(layout::RANGE_TYPE)
            .ok_or_else(|| CodegenError::internal("the built-in `Range` layout is missing"))?;
        Ok((
            layout.field("start").expect("checked above").offset,
            layout.field("end").expect("checked above").offset,
            layout.field("inclusive").expect("checked above").offset,
        ))
    }

    /// Lower `a..b` to the built-in `Range` object, matching what the bytecode
    /// backend builds so `r.start` / `r.end` / `r.inclusive` read the same.
    ///
    /// A range written directly as a `for` subject never reaches here — that
    /// case lowers to a counted loop with no object at all.
    pub(super) fn lower_range_value(
        &mut self,
        start: Option<&Expression>,
        end: Option<&Expression>,
        inclusive: bool,
        span: &Span,
    ) -> CodegenResult<Value> {
        let (start_offset, end_offset, inclusive_offset) = self.range_layout(span)?;
        let size = self
            .l
            .layouts
            .structs
            .get(layout::RANGE_TYPE)
            .expect("checked by range_layout")
            .size;

        let object = self.alloc_object(size, runtime::KIND_STRUCT)?;
        // An omitted bound stays at the zero `lira_rt_alloc` already wrote.
        if let Some(start) = start {
            let value = self.lower_expr_value(start, &Type::Int)?;
            self.store_at(object, start_offset, &Type::Int, value)?;
        }
        if let Some(end) = end {
            let value = self.lower_expr_value(end, &Type::Int)?;
            self.store_at(object, end_offset, &Type::Int, value)?;
        }
        let flag = self.builder.ins().iconst(types::I8, i64::from(inclusive));
        self.store_at(object, inclusive_offset, &Type::Bool, flag)?;
        Ok(object)
    }

    /// A counted loop whose inclusivity is only known at run time, which is the
    /// case when the range arrived as a value rather than as literal syntax.
    pub(super) fn lower_dynamic_range_loop(
        &mut self,
        variable: &str,
        start: Value,
        end: Value,
        inclusive: Value,
        body: &AstBlock,
    ) -> CodegenResult<bool> {
        self.push_scope();
        let counter = self.declare_local(variable, Type::Int, Some(start))?;

        let header = self.builder.create_block();
        let body_block = self.builder.create_block();
        let step = self.builder.create_block();
        let exit = self.builder.create_block();

        self.jump_to(header, &[]);
        self.goto(header);
        let current = self.builder.use_var(counter);
        let below = self.builder.ins().icmp(IntCC::SignedLessThan, current, end);
        let at_end = self.builder.ins().icmp(IntCC::Equal, current, end);
        // `i < end || (inclusive && i == end)`
        let at_end_counts = self.builder.ins().band(at_end, inclusive);
        let more = self.builder.ins().bor(below, at_end_counts);
        self.builder.ins().brif(more, body_block, &[], exit, &[]);
        self.terminated = true;

        self.goto(body_block);
        self.loops.push(LoopFrame {
            continue_to: step,
            exit,
            exit_used: true,
        });
        let terminated = self.lower_block(body)?;
        self.loops.pop();
        if !terminated {
            self.jump_to(step, &[]);
        }

        self.goto(step);
        let current = self.builder.use_var(counter);
        let next = self.builder.ins().iadd_imm_s(current, 1);
        self.builder.def_var(counter, next);
        self.jump_to(header, &[]);

        self.goto(exit);
        self.pop_scope();
        Ok(false)
    }
}

//! Pattern compilation, destructuring bindings, and match arm test/bind emission.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::CodeGenerator;
use crate::ast::*;
use crate::collections::HashMap;
use crate::errors::CodegenError;
use lira_core::bytecode::Constant;
use lira_core::opcode::Opcode;

impl CodeGenerator {
    /// Define local variables for all bindings in a pattern (without initializing)
    pub(super) fn define_pattern_locals(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            PatternKind::Variable(name) => {
                self.define_local(name);
            }
            PatternKind::Wildcard => {
                // Wildcard doesn't define any variables
            }
            PatternKind::Tuple(patterns) => {
                for pat in patterns {
                    self.define_pattern_locals(pat);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for (_, pat) in fields {
                    self.define_pattern_locals(pat);
                }
            }
            _ => {}
        }
    }

    /// Generate code to bind a pattern to a value on the stack
    /// The value should already be on the stack when this is called
    pub(super) fn generate_pattern_binding(&mut self, pattern: &Pattern, init: &Expression) {
        match &pattern.kind {
            PatternKind::Variable(name) => {
                // Try to infer type from initializer for method dispatch
                if let Some(declared_type) = self.binding_type(pattern) {
                    self.define_local_type(name, &declared_type.display_name());
                } else if let Some(inferred_type) = self.expr_type_name(init) {
                    self.define_local_type(name, &inferred_type);
                } else if let ExpressionKind::Call { callee, .. } = &init.kind {
                    if let ExpressionKind::FieldAccess { object, .. } = &callee.kind {
                        if let ExpressionKind::Identifier(type_name) = &object.kind {
                            self.define_local_type(name, type_name);
                        }
                    } else if let ExpressionKind::Identifier(func_name) = &callee.kind {
                        // Check if function name matches a constructor pattern like "typename_*"
                        // e.g., "timestamp_now" -> "Timestamp", "timestamp_from_ms" -> "Timestamp"
                        let type_names: Vec<String> = self.impl_methods.keys().cloned().collect();
                        for type_name in type_names {
                            let prefix = type_name.to_lowercase() + "_";
                            if func_name.starts_with(&prefix) {
                                self.define_local_type(name, &type_name);
                                break;
                            }
                        }
                    }
                } else if let ExpressionKind::StructLiteral { name: Some(sn), .. } = &init.kind {
                    self.define_local_type(name, sn);
                }

                // Simple variable binding - store the value
                let slot = self.define_local(name);
                if self.is_global_mutable(name) {
                    self.emit_copy_value();
                    self.emit_new_global_cell();
                } else {
                    self.emit_copy_value();
                }
                self.emit_opcode(Opcode::StoreLocal);
                self.emit_u16(slot);
            }
            PatternKind::Wildcard => {
                // Wildcard - just pop the value
                self.emit_opcode(Opcode::Pop);
            }
            PatternKind::Tuple(patterns) => {
                // Tuple/array destructuring
                // Stack has the tuple/array on top
                // We need to extract each element and bind it
                for (i, pat) in patterns.iter().enumerate().rev() {
                    // Duplicate the tuple for each extraction (except the last)
                    if i > 0 {
                        self.emit_opcode(Opcode::Dup);
                    }
                    // Load the index
                    let idx = self.add_constant(Constant::Int(i as i64));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(idx);
                    // Get the element
                    self.emit_opcode(Opcode::ArrayGet);
                    // Recursively bind this element
                    self.generate_pattern_binding_simple(pat);
                }
            }
            PatternKind::Struct { fields, .. } => {
                // Struct destructuring
                // Stack has the struct object on top
                for (i, (field_name, pat)) in fields.iter().enumerate().rev() {
                    // Duplicate the struct for each field extraction (except the last)
                    if i > 0 {
                        self.emit_opcode(Opcode::Dup);
                    }
                    // Get the field
                    let field_idx = self.add_constant(Constant::String(field_name.clone()));
                    self.emit_opcode(Opcode::GetField);
                    self.emit_u16(field_idx);
                    // Recursively bind this field
                    self.generate_pattern_binding_simple(pat);
                }
            }
            _ => {
                // For other patterns, just pop (shouldn't happen in var declarations)
                self.emit_opcode(Opcode::Pop);
            }
        }
    }

    /// Simple pattern binding (for nested patterns where we don't need type inference)
    pub(super) fn generate_pattern_binding_simple(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            PatternKind::Variable(name) => {
                let slot = self.define_local(name);
                self.emit_copy_value();
                self.emit_opcode(Opcode::StoreLocal);
                self.emit_u16(slot);
            }
            PatternKind::Wildcard => {
                self.emit_opcode(Opcode::Pop);
            }
            PatternKind::Tuple(patterns) => {
                for (i, pat) in patterns.iter().enumerate().rev() {
                    if i > 0 {
                        self.emit_opcode(Opcode::Dup);
                    }
                    let idx = self.add_constant(Constant::Int(i as i64));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(idx);
                    self.emit_opcode(Opcode::ArrayGet);
                    self.generate_pattern_binding_simple(pat);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for (i, (field_name, pat)) in fields.iter().enumerate().rev() {
                    if i > 0 {
                        self.emit_opcode(Opcode::Dup);
                    }
                    let field_idx = self.add_constant(Constant::String(field_name.clone()));
                    self.emit_opcode(Opcode::GetField);
                    self.emit_u16(field_idx);
                    self.generate_pattern_binding_simple(pat);
                }
            }
            _ => {
                self.emit_opcode(Opcode::Pop);
            }
        }
    }

    /// Whether a pattern emits a runtime test (vs. always matching by binding).
    /// Literals, constructors, and ranges always test; a tuple tests if any
    /// element does; or-patterns/bindings test if any alternative/inner does.
    /// Struct patterns don't need a runtime check (the type checker ensures the
    /// type matches) but do need variable binding in `bind_pattern_variables`.
    pub(super) fn pattern_needs_check(pattern: &Pattern) -> bool {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Variable(_) => false,
            PatternKind::Literal(_)
            | PatternKind::Constructor { .. }
            | PatternKind::Range { .. } => true,
            PatternKind::Tuple(patterns) => patterns.iter().any(Self::pattern_needs_check),
            PatternKind::Or(patterns) => patterns.iter().any(Self::pattern_needs_check),
            PatternKind::Binding { pattern, .. } => Self::pattern_needs_check(pattern),
            PatternKind::Struct { .. } => false,
        }
    }

    /// Test a sub-pattern against a value on top of the stack, consuming it and
    /// leaving a single boolean. Used inside tuple-pattern checks so that
    /// literal/constructor elements emit their equality guard recursively.
    /// Precondition: `Self::pattern_needs_check(pattern)` is true.
    pub(super) fn generate_subpattern_test(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            PatternKind::Literal(expr) => {
                self.generate_expression(expr);
                self.emit_opcode(Opcode::Eq);
            }
            PatternKind::Constructor { .. } => {
                self.generate_pattern_check(pattern);
            }
            PatternKind::Tuple(_) => {
                // Nested tuple: reuse the full tuple check, which leaves a bool.
                // generate_pattern_check returns true only when no test is needed,
                // but the precondition guarantees a test is required here.
                self.generate_pattern_check(pattern);
            }
            PatternKind::Range { .. }
            | PatternKind::Struct { .. }
            | PatternKind::Binding { .. }
            | PatternKind::Or(_) => {
                // These patterns need a runtime check — delegate to the full
                // pattern check which consumes the element and leaves a bool.
                self.generate_pattern_check(pattern);
            }
            _ => {
                // Unreachable: pattern_needs_check would have returned false,
                // preventing generate_subpattern_test from being called.
                self.emit_opcode(Opcode::Pop);
                let false_idx = self.add_constant(Constant::Bool(false));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(false_idx);
            }
        }
    }

    /// Generate pattern check code.
    /// Returns true if the pattern always matches (wildcard, variable).
    /// For patterns that need runtime checks, leaves a bool on the stack.
    pub(super) fn generate_pattern_check(&mut self, pattern: &Pattern) -> bool {
        match &pattern.kind {
            PatternKind::Wildcard => {
                // Wildcard always matches - pop the subject we just loaded
                self.emit_opcode(Opcode::Pop);
                true
            }
            PatternKind::Variable(_) => {
                // Variable binding always matches - pop the subject
                self.emit_opcode(Opcode::Pop);
                true
            }
            PatternKind::Literal(expr) => {
                // Compare subject with literal value
                self.generate_expression(expr);
                self.emit_opcode(Opcode::Eq);
                false // Needs runtime check
            }
            PatternKind::Constructor { name, fields } => {
                // For enum variants, check the __variant field matches
                // Pattern name is like "Color::Red" or "Option::Some" - extract variant name
                let variant_name = if let Some(pos) = name.rfind("::") {
                    &name[pos + 2..]
                } else {
                    name.as_str()
                };

                // Keep the subject available for payload sub-pattern checks.
                let subject_slot = self.alloc_temp();
                self.store_temp(subject_slot);

                // Optional enums use `null` for absence. Reject that path
                // before reading `__variant`; `GetField` correctly diagnoses
                // ordinary invalid programs, but a constructor pattern over an
                // absent optional is a normal non-match. The same short-circuit
                // prevents payload checks for a different variant from
                // inspecting an incompatible `__data` shape.
                let mut failure_patches = Vec::new();
                self.load_temp(subject_slot);
                let null = self.add_constant(Constant::Null);
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(null);
                self.emit_opcode(Opcode::Eq);
                self.emit_opcode(Opcode::JumpIfTrue);
                failure_patches.push(self.current_offset());
                self.emit_i16(0);

                // Check __variant field matches (same for all variants).
                self.load_temp(subject_slot);
                let variant_field = self.add_constant(Constant::String("__variant".to_string()));
                self.emit_opcode(Opcode::GetField);
                self.emit_u16(variant_field);
                // Stack now has the variant name string
                // Compare with expected variant
                let expected = self.add_constant(Constant::String(variant_name.to_string()));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(expected);
                self.emit_opcode(Opcode::Eq);
                self.emit_opcode(Opcode::JumpIfFalse);
                failure_patches.push(self.current_offset());
                self.emit_i16(0);

                for (index, field) in fields.iter().enumerate() {
                    if !Self::pattern_needs_check(field) {
                        continue;
                    }
                    self.load_temp(subject_slot);
                    let data_field = self.add_constant(Constant::String("__data".to_string()));
                    self.emit_opcode(Opcode::GetField);
                    self.emit_u16(data_field);
                    if fields.len() > 1 {
                        let index = self.add_constant(Constant::Int(index as i64));
                        self.emit_opcode(Opcode::LoadConst);
                        self.emit_u16(index);
                        self.emit_opcode(Opcode::ArrayGet);
                    }
                    self.generate_subpattern_test(field);
                    self.emit_opcode(Opcode::JumpIfFalse);
                    failure_patches.push(self.current_offset());
                    self.emit_i16(0);
                }

                let matched = self.add_constant(Constant::Bool(true));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(matched);
                self.emit_opcode(Opcode::Jump);
                let end_patch = self.current_offset();
                self.emit_i16(0);

                let failure_offset = self.current_offset();
                for patch in failure_patches {
                    self.patch_jump(patch, failure_offset);
                }
                let missed = self.add_constant(Constant::Bool(false));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(missed);
                self.patch_jump(end_patch, self.current_offset());

                // Stack now has one boolean. The match code reloads the
                // subject for binding only after it succeeds.
                false
            }
            PatternKind::Tuple(patterns) => {
                // A tuple pattern only needs a runtime test if one of its
                // sub-patterns is a literal/constructor (or a nested tuple that
                // itself needs a test). Variable/wildcard elements just bind.
                if !patterns.iter().any(Self::pattern_needs_check) {
                    // Nothing to test - pop the subject (reloaded later for binding)
                    self.emit_opcode(Opcode::Pop);
                    return true;
                }

                // Stash the tuple in a temp local so we can index into it
                // repeatedly without stack juggling. Stack: [tuple] -> [].
                let tuple_slot = self.next_local;
                self.next_local += 1;
                self.emit_opcode(Opcode::StoreLocal);
                self.emit_u16(tuple_slot);

                // Build a single boolean by AND-ing the tests of each
                // sub-pattern that needs one. Seed the accumulator with `true`.
                let true_idx = self.add_constant(Constant::Bool(true));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(true_idx);
                // Stack: [acc]

                for (i, pat) in patterns.iter().enumerate() {
                    if !Self::pattern_needs_check(pat) {
                        continue;
                    }
                    // Load element i from the stashed tuple.
                    self.emit_opcode(Opcode::LoadLocal);
                    self.emit_u16(tuple_slot);
                    let idx = self.add_constant(Constant::Int(i as i64));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(idx);
                    self.emit_opcode(Opcode::ArrayGet);
                    // Stack: [acc, element]
                    // Recursively test the element; leaves a bool, consuming it.
                    self.generate_subpattern_test(pat);
                    // Stack: [acc, test]
                    self.emit_opcode(Opcode::And);
                    // Stack: [acc']
                }

                // Stack: [acc] - the combined boolean.
                false // Needs runtime check
            }
            PatternKind::Struct { .. } => {
                // Struct patterns always match (the type checker already ensures
                // the subject is the right type). Destructuring happens in
                // `bind_pattern_variables`. Pop the subject — it will be
                // reloaded for binding.
                self.emit_opcode(Opcode::Pop);
                true
            }
            PatternKind::Range {
                start,
                end,
                inclusive,
            } => {
                // Range pattern `lo..hi` or `lo..=hi`: check if subject is
                // within [low, high]. Start and end are literal patterns.
                // Stack: [subject]
                //
                // Strategy: save subject, compare low and high bounds, AND.
                let low_expr = match &start.kind {
                    PatternKind::Literal(expr) => expr,
                    _ => {
                        self.errors.push(CodegenError::GenericError {
                            message: "range start must be a literal".to_string(),
                        });
                        self.emit_opcode(Opcode::Pop);
                        let false_idx = self.add_constant(Constant::Bool(false));
                        self.emit_opcode(Opcode::LoadConst);
                        self.emit_u16(false_idx);
                        return false;
                    }
                };
                let high_expr = match &end.kind {
                    PatternKind::Literal(expr) => expr,
                    _ => {
                        self.errors.push(CodegenError::GenericError {
                            message: "range end must be a literal".to_string(),
                        });
                        self.emit_opcode(Opcode::Pop);
                        let false_idx = self.add_constant(Constant::Bool(false));
                        self.emit_opcode(Opcode::LoadConst);
                        self.emit_u16(false_idx);
                        return false;
                    }
                };

                // Save a copy of subject for the high-bound comparison.
                let subj_copy = self.alloc_temp();
                self.emit_opcode(Opcode::Dup);
                self.store_temp(subj_copy);
                // Stack: [subject]

                // Compare subject >= low
                self.generate_expression(low_expr);
                self.emit_opcode(Opcode::Ge);
                // Stack: [low_ok]
                let low_ok = self.alloc_temp();
                self.store_temp(low_ok);
                // Stack: []

                // Compare subject <= high (or < for exclusive)
                self.load_temp(subj_copy);
                self.generate_expression(high_expr);
                if *inclusive {
                    self.emit_opcode(Opcode::Le);
                } else {
                    self.emit_opcode(Opcode::Lt);
                }
                // Stack: [high_ok]

                // AND both checks
                self.load_temp(low_ok);
                self.emit_opcode(Opcode::And);
                // Stack: [combined_bool]

                false // Needs runtime check
            }
            PatternKind::Or(patterns) => {
                // Or-pattern `A | B`: matches if any sub-pattern matches.
                // The subject is on the stack. We save it and OR the checks.
                if patterns.is_empty() {
                    self.emit_opcode(Opcode::Pop);
                    let false_idx = self.add_constant(Constant::Bool(false));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(false_idx);
                    return false;
                }

                // If any sub-pattern always matches, the whole pattern does.
                if patterns.iter().any(|p| !Self::pattern_needs_check(p)) {
                    self.emit_opcode(Opcode::Pop);
                    return true;
                }

                // Save subject for reuse across sub-pattern checks.
                let subj = self.alloc_temp();
                self.store_temp(subj);
                // Stack: []

                // Accumulator starts at false.
                let false_idx = self.add_constant(Constant::Bool(false));
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(false_idx);
                // Stack: [false_acc]

                for pa in patterns {
                    // Reload and duplicate subject for this sub-pattern.
                    self.load_temp(subj);
                    self.emit_opcode(Opcode::Dup);
                    self.store_temp(subj);
                    // Stack: [acc, subject]

                    // Check this sub-pattern inline (consumes subject, leaves
                    // bool). We can't call generate_pattern_check because that
                    // function also handles "always matches" cases differently.
                    match &pa.kind {
                        PatternKind::Literal(expr) => {
                            self.generate_expression(expr);
                            self.emit_opcode(Opcode::Eq);
                        }
                        PatternKind::Constructor { name, .. } => {
                            let variant_name = name
                                .rfind("::")
                                .map_or(name.as_str(), |pos| &name[pos + 2..]);
                            let variant_field =
                                self.add_constant(Constant::String("__variant".to_string()));
                            self.emit_opcode(Opcode::GetField);
                            self.emit_u16(variant_field);
                            let expected =
                                self.add_constant(Constant::String(variant_name.to_string()));
                            self.emit_opcode(Opcode::LoadConst);
                            self.emit_u16(expected);
                            self.emit_opcode(Opcode::Eq);
                        }
                        PatternKind::Range {
                            start,
                            end,
                            inclusive,
                        } => {
                            let low_expr = match &start.kind {
                                PatternKind::Literal(expr) => expr,
                                _ => {
                                    self.errors.push(CodegenError::GenericError {
                                        message: "range start in or-pattern must be a literal"
                                            .to_string(),
                                    });
                                    self.emit_opcode(Opcode::Pop);
                                    let fi = self.add_constant(Constant::Bool(false));
                                    self.emit_opcode(Opcode::LoadConst);
                                    self.emit_u16(fi);
                                    return false;
                                }
                            };
                            let high_expr = match &end.kind {
                                PatternKind::Literal(expr) => expr,
                                _ => {
                                    self.errors.push(CodegenError::GenericError {
                                        message: "range end in or-pattern must be a literal"
                                            .to_string(),
                                    });
                                    self.emit_opcode(Opcode::Pop);
                                    let fi = self.add_constant(Constant::Bool(false));
                                    self.emit_opcode(Opcode::LoadConst);
                                    self.emit_u16(fi);
                                    return false;
                                }
                            };
                            // Stack: [acc, subject]
                            let rc = self.alloc_temp();
                            self.emit_opcode(Opcode::Dup);
                            self.store_temp(rc);
                            self.generate_expression(low_expr);
                            self.emit_opcode(Opcode::Ge);
                            let lk = self.alloc_temp();
                            self.store_temp(lk);
                            self.load_temp(rc);
                            self.generate_expression(high_expr);
                            if *inclusive {
                                self.emit_opcode(Opcode::Le);
                            } else {
                                self.emit_opcode(Opcode::Lt);
                            }
                            self.load_temp(lk);
                            self.emit_opcode(Opcode::And);
                        }
                        PatternKind::Struct { .. } => {
                            self.emit_opcode(Opcode::Pop);
                            let ti = self.add_constant(Constant::Bool(true));
                            self.emit_opcode(Opcode::LoadConst);
                            self.emit_u16(ti);
                        }
                        _ => {
                            self.emit_opcode(Opcode::Pop);
                            let fi = self.add_constant(Constant::Bool(false));
                            self.emit_opcode(Opcode::LoadConst);
                            self.emit_u16(fi);
                        }
                    }
                    // Stack: [acc, check_bool]
                    self.emit_opcode(Opcode::Or);
                    // Stack: [new_acc]
                }
                // Stack: [acc]

                false // Needs runtime check
            }
            PatternKind::Binding { pattern: inner, .. } => {
                // Binding pattern `x @ inner`: delegate the runtime check to
                // the inner pattern. Variable binding (the `@ x` part) is
                // handled by `bind_pattern_variables`.
                // Stack: [subject]
                self.generate_pattern_check(inner)
            }
        }
    }

    /// Bind into predeclared slots when alternatives of an or-pattern converge
    /// on one arm body. Ordinary patterns pass `None` and allocate their slots
    /// while binding.
    pub(super) fn bind_pattern_variables_to(
        &mut self,
        pattern: &Pattern,
        targets: Option<&HashMap<String, u16>>,
    ) {
        match &pattern.kind {
            PatternKind::Variable(name) => {
                // Bind the subject to this variable
                let slot = targets
                    .and_then(|targets| targets.get(name).copied())
                    .unwrap_or_else(|| self.define_local(name));
                self.emit_copy_value();
                self.emit_opcode(Opcode::StoreLocal);
                self.emit_u16(slot);
            }
            PatternKind::Wildcard => {
                // Discard the value
                self.emit_opcode(Opcode::Pop);
            }
            PatternKind::Literal(_) => {
                // No binding needed
                self.emit_opcode(Opcode::Pop);
            }
            PatternKind::Binding { name, pattern } => {
                // Keep the original subject for the inner pattern, while the
                // named whole value crosses the same value-semantic boundary
                // as an ordinary variable binding. `Dup` alone aliases
                // mutable structs, which makes `whole @ pattern` observably
                // different from `let whole = subject`.
                self.emit_opcode(Opcode::Dup);
                self.emit_copy_value();
                let slot = targets
                    .and_then(|targets| targets.get(name).copied())
                    .unwrap_or_else(|| self.define_local(name));
                self.emit_opcode(Opcode::StoreLocal);
                self.emit_u16(slot);
                self.bind_pattern_variables_to(pattern, targets);
            }
            PatternKind::Constructor { fields, .. } => {
                // For enum variants with data, extract from __data field
                // Stack has the enum object on top
                if fields.is_empty() {
                    // No fields to bind - just pop the subject
                    self.emit_opcode(Opcode::Pop);
                } else if fields.len() == 1 {
                    // Single field - __data contains the value directly
                    let data_field = self.add_constant(Constant::String("__data".to_string()));
                    self.emit_opcode(Opcode::GetField);
                    self.emit_u16(data_field);
                    // Bind the field pattern to this value
                    self.bind_pattern_variables_to(&fields[0], targets);
                } else {
                    // Multiple fields - __data is an array
                    let data_field = self.add_constant(Constant::String("__data".to_string()));
                    self.emit_opcode(Opcode::GetField);
                    self.emit_u16(data_field);
                    // For each field, extract from array and bind
                    for (i, field) in fields.iter().enumerate() {
                        self.emit_opcode(Opcode::Dup);
                        let idx = self.add_constant(Constant::Int(i as i64));
                        self.emit_opcode(Opcode::LoadConst);
                        self.emit_u16(idx);
                        self.emit_opcode(Opcode::ArrayGet);
                        self.bind_pattern_variables_to(field, targets);
                    }
                    // Pop the data array
                    self.emit_opcode(Opcode::Pop);
                }
            }
            PatternKind::Tuple(patterns) => {
                // Destructure tuple (compiled as array) and bind each element
                // Stack has the tuple (array) on top
                for (i, pat) in patterns.iter().enumerate() {
                    // Dup the tuple so we can extract multiple elements
                    self.emit_opcode(Opcode::Dup);
                    // Push index
                    let idx = self.add_constant(Constant::Int(i as i64));
                    self.emit_opcode(Opcode::LoadConst);
                    self.emit_u16(idx);
                    // Get element at index
                    self.emit_opcode(Opcode::ArrayGet);
                    // Recursively bind this element's pattern
                    self.bind_pattern_variables_to(pat, targets);
                }
                // Pop the original tuple
                self.emit_opcode(Opcode::Pop);
            }
            PatternKind::Struct { fields, .. } => {
                // Destructure struct and bind each field. Stack has the struct.
                for (field_name, pat) in fields.iter() {
                    self.emit_opcode(Opcode::Dup);
                    let field_idx = self.add_constant(Constant::String(field_name.clone()));
                    self.emit_opcode(Opcode::GetField);
                    self.emit_u16(field_idx);
                    self.bind_pattern_variables_to(pat, targets);
                }
                // Pop the original struct
                self.emit_opcode(Opcode::Pop);
            }
            PatternKind::Or(patterns) => {
                // Or-pattern: bind variables from the first arm (the checker
                // ensures all arms bind the same variables). Match lowering
                // expands ORs before reaching this fallback.
                if let Some(first) = patterns.first() {
                    self.bind_pattern_variables_to(first, targets);
                } else {
                    self.emit_opcode(Opcode::Pop);
                }
            }
            _ => {
                // Other patterns
                self.emit_opcode(Opcode::Pop);
            }
        }
    }
}

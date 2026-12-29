//! Expression type checking, binary operators, exhaustiveness, and field/method resolution.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::suggest::best_suggestion;
use super::{
    GenericInstantiation, Symbol, SymbolKind, Type, TypeChecker, TypeDefKind, BUILTIN_RANGE_TYPE,
};

const PRIMITIVE_TYPE_NAMES: &[&str] = &[
    "int", "float", "bool", "string", "char", "any", "void", "int8", "int16", "int32", "int64",
    "uint8", "byte", "uint16", "uint32", "uint64", "List", "Array", "Map", "Result", "Channel",
];
use crate::ast::*;
use crate::collections::{HashMap, HashSet};
use crate::errors::{CheckerError, IntContext, TypeContext};
use crate::ids::SymbolId;

impl TypeChecker {
    /// Look up the declared type of a member (`field` or method) on `owner` by
    /// consulting the already-collected type definitions and impl methods. Pure:
    /// emits no diagnostics. Returns `None` for unknown members.
    pub(super) fn member_type_on(&self, owner: &Type, member: &str) -> Option<Type> {
        let name = match owner {
            Type::Struct(n) | Type::Class(n) => n.as_str(),
            _ => return None,
        };
        if let Some(type_def) = self.env.lookup_type(name) {
            let (fields, methods) = match &type_def.kind {
                TypeDefKind::Struct { fields, methods } => (fields, methods),
                TypeDefKind::Class {
                    fields, methods, ..
                } => (fields, methods),
                _ => return None,
            };
            for (fname, fty, _) in fields {
                if fname == member {
                    return Some(fty.clone());
                }
            }
            for (mname, mty, _) in methods {
                if mname == member {
                    return Some(mty.clone());
                }
            }
        }
        self.impl_method_to_function(name, member)
    }

    /// Resolve named call arguments against a function's declared parameter
    /// names, returning the arguments rearranged into declaration order.
    ///
    /// Positional arguments fill parameter slots left-to-right; named arguments
    /// are placed into the slot whose name matches. Validation errors (unknown
    /// argument name, duplicate binding, or a missing required parameter that no
    /// argument supplies) are reported via the type environment, and `None` is
    /// returned so callers can fall back to source order for error recovery.
    ///
    /// `param_names` already excludes the implicit `self` for method calls.
    /// `param_has_default[i]` indicates whether `param_names[i]` has a default
    /// value (also excluding `self`); a skipped slot is only an error when its
    /// parameter has no default.
    ///
    /// Returns one slot per parameter, in declaration order: `Some(arg)` when an
    /// argument was supplied, `None` when the slot is left to its default. This
    /// alignment lets the caller type-check each supplied argument against its
    /// matched parameter, and lets codegen fill defaulted gaps.
    pub(super) fn reorder_named_args<'a>(
        &mut self,
        args: &'a [crate::ast::Argument],
        param_names: &[String],
        param_has_default: &[bool],
        span: &Span,
    ) -> Option<Vec<Option<&'a crate::ast::Argument>>> {
        // slots[i] holds the argument bound to param_names[i], if any.
        let mut slots: Vec<Option<&'a crate::ast::Argument>> = vec![None; param_names.len()];
        let mut ok = true;

        for (pos, arg) in args.iter().enumerate() {
            match &arg.name {
                None => {
                    // Positional argument binds to the parameter at the same index.
                    // (The parser guarantees positionals precede named args.)
                    if pos < slots.len() {
                        slots[pos] = Some(arg);
                    }
                    // Excess positional args are caught by the arg-count check.
                }
                Some(name) => match param_names.iter().position(|p| p == name) {
                    Some(idx) => {
                        if slots[idx].is_some() {
                            self.env.error(
                                &arg.span,
                                format!("Duplicate value for parameter '{}'", name),
                            );
                            ok = false;
                        } else {
                            slots[idx] = Some(arg);
                        }
                    }
                    None => {
                        self.env
                            .error(&arg.span, format!("Unknown named argument '{}'", name));
                        ok = false;
                    }
                },
            }
        }

        // A slot left empty is only an error when its parameter has no default;
        // defaulted slots are filled by codegen (even in the middle of the list).
        // Trailing empties beyond the last filled slot are likewise fine when
        // defaulted, and otherwise caught by the arg-count check.
        let last_filled = slots.iter().rposition(|s| s.is_some());
        if let Some(last) = last_filled {
            for (idx, slot) in slots.iter().enumerate().take(last + 1) {
                let has_default = param_has_default.get(idx).copied().unwrap_or(false);
                if slot.is_none() && !has_default {
                    self.env.error(
                        span,
                        format!("Missing value for parameter '{}'", param_names[idx]),
                    );
                    ok = false;
                }
            }
        }

        if !ok {
            return None;
        }

        // Preserve full slot alignment (one entry per parameter) so the caller
        // can match each supplied argument to its parameter and codegen can fill
        // the defaulted gaps.
        Some(slots)
    }

    pub(super) fn check_expression(&mut self, expr: &Expression) -> Type {
        let ty = self.check_expression_inner(expr);
        // Record the type in semantic tables
        self.sema.expr_types.insert(expr.id, ty.clone());
        ty
    }

    /// Check a named struct/class literal against the aggregate declaration.
    ///
    /// Field initializers are named rather than positional, so declaration
    /// order is intentionally irrelevant.  The parser does not support field
    /// defaults; consequently every declared field is required.  Classes use
    /// the complete inherited field set, matching field access and codegen's
    /// object layout.
    pub(super) fn check_named_aggregate_literal(
        &mut self,
        expr: &Expression,
        type_name: &str,
        fields: &[(String, Expression)],
    ) -> Type {
        let Some(type_def) = self.env.lookup_type(type_name).cloned() else {
            let suggestion = self.suggest_aggregate_type_name(type_name);
            self.env.record_error(CheckerError::UnknownType {
                name: type_name.to_string(),
                span: expr.span.clone(),
                suggestion,
            });
            // Still check child expressions so error-tolerant analysis retains
            // their types and diagnostics.
            for (_, value) in fields {
                self.check_expression(value);
            }
            return Type::Unknown;
        };
        let generic_params = self
            .env
            .generic_type_params(type_name)
            .map(<[String]>::to_vec)
            .unwrap_or_default();

        let (aggregate_type, declared_fields) = match type_def.kind {
            TypeDefKind::Struct { fields, .. } => (Type::Struct(type_name.to_string()), fields),
            TypeDefKind::Class { .. } => (
                Type::Class(type_name.to_string()),
                self.env.get_class_fields(type_name),
            ),
            _ => {
                self.env.error(
                    &expr.span,
                    format!("Type '{}' is not a struct or class", type_name),
                );
                for (_, value) in fields {
                    self.check_expression(value);
                }
                return Type::Unknown;
            }
        };

        let mut supplied_fields = HashSet::with_capacity(fields.len());
        let mut generic_bindings = HashMap::new();
        for (field_name, value) in fields {
            if !supplied_fields.insert(field_name) {
                self.env.error(
                    &value.span,
                    format!("Duplicate field '{}' in {} literal", field_name, type_name),
                );
            }

            let actual_type = self.check_expression(value);
            match declared_fields
                .iter()
                .find(|(declared_name, _, _)| declared_name == field_name)
            {
                Some((_, expected_type, _)) => {
                    let inference_ok = self.infer_type_bindings(
                        expected_type,
                        &actual_type,
                        &mut generic_bindings,
                    );
                    let concrete_expected = self.substitute_type(expected_type, &generic_bindings);
                    if !inference_ok
                        || !self.expression_compatible(value, &actual_type, &concrete_expected)
                    {
                        self.env.record_error(CheckerError::TypeMismatch {
                            expected: concrete_expected,
                            got: actual_type,
                            span: value.span.clone(),
                        });
                    }
                }
                None => {
                    let suggestion = best_suggestion(
                        field_name,
                        declared_fields.iter().map(|(n, _, _)| n.as_str()),
                    );
                    self.env.record_error(CheckerError::UnknownField {
                        field: field_name.clone(),
                        on_type: type_name.to_string(),
                        span: value.span.clone(),
                        suggestion,
                    });
                }
            }
        }

        for (field_name, _, _) in &declared_fields {
            if !supplied_fields.contains(field_name) {
                self.env.error(
                    &expr.span,
                    format!("Missing field '{}' in {} literal", field_name, type_name),
                );
            }
        }

        if generic_params.is_empty() {
            aggregate_type
        } else {
            let mut args = Vec::with_capacity(generic_params.len());
            for param in generic_params {
                if let Some(bound) = generic_bindings.get(&param) {
                    args.push(bound.clone());
                } else {
                    self.env.error(
                        &expr.span,
                        format!(
                            "Cannot infer type argument '{}' for '{}' literal",
                            param, type_name
                        ),
                    );
                    args.push(Type::Unknown);
                }
            }
            self.make_generic_type(type_name, args)
        }
    }

    pub(super) fn check_expression_inner(&mut self, expr: &Expression) -> Type {
        match &expr.kind {
            ExpressionKind::IntLiteral(_) => Type::Int,
            ExpressionKind::FloatLiteral(_) => Type::Float,
            ExpressionKind::BoolLiteral(_) => Type::Bool,
            ExpressionKind::StringLiteral(_) => Type::String,
            ExpressionKind::CharLiteral(_) => Type::Char,
            ExpressionKind::Null => Type::Null,

            ExpressionKind::Identifier(name) => {
                // Handle 'this' keyword — refers to the current instance (self)
                if name == "this" {
                    if let Some(current_owner) = self.current_type_name.clone() {
                        return self.current_owner_type(&current_owner);
                    } else {
                        self.env.error(
                            &expr.span,
                            "'this' can only be used inside a class".to_string(),
                        );
                        return Type::Unknown;
                    }
                }

                // Handle 'super' keyword for parent class access
                if name == "super" {
                    if let Some(ref current_class) = self.current_type_name {
                        if let Some(parent) = self.env.get_parent_class(current_class) {
                            return Type::Class(parent);
                        } else {
                            self.env.error(
                                &expr.span,
                                format!(
                                    "'super' used in class '{}' which has no parent class",
                                    current_class
                                ),
                            );
                            return Type::Unknown;
                        }
                    } else {
                        self.env.error(
                            &expr.span,
                            "'super' can only be used inside a class".to_string(),
                        );
                        return Type::Unknown;
                    }
                }

                if let Some(symbol) = self.env.lookup(name) {
                    // Record this identifier *use* as a reference to the
                    // binding it resolves to. The declaration site already
                    // inserted the `symbols` entry; here we only link the use
                    // node to the binding's stable id so that all uses of one
                    // binding share an id (scope-aware references/rename).
                    let sym_id = symbol.id;
                    let sym_ty = symbol.ty.clone();
                    self.sema.symbol_refs.insert(expr.id, sym_id);
                    sym_ty
                } else if let Some(type_def) = self.env.lookup_type(name) {
                    // If it's a type name, return the corresponding type
                    // This allows static method calls like Counter.new()
                    match &type_def.kind {
                        TypeDefKind::Struct { .. } => Type::Struct(name.clone()),
                        TypeDefKind::Class { .. } => Type::Class(name.clone()),
                        TypeDefKind::Enum { .. } => Type::Enum(name.clone()),
                        TypeDefKind::Alias(ty) => ty.clone(),
                        _ => Type::Unknown,
                    }
                } else if self.env.get_impl_methods(name).is_some() {
                    // Built-in type with impl methods (e.g., impl string { ... })
                    // Return a struct type so FieldAccess can look up methods
                    Type::Struct(name.clone())
                } else {
                    let suggestion = self.suggest_variable(name);
                    self.env.record_error(CheckerError::UndefinedVariable {
                        name: name.clone(),
                        span: expr.span.clone(),
                        suggestion,
                    });
                    Type::Unknown
                }
            }

            ExpressionKind::Binary { left, op, right } => {
                let left_type = self.check_expression(left);
                let right_type = self.check_expression(right);
                self.check_binary_op(&left_type, *op, &right_type, &expr.span)
            }

            ExpressionKind::Unary { op, operand } => {
                let operand_type = self.check_expression(operand);

                match op {
                    UnaryOp::Neg => {
                        if !operand_type.is_numeric() {
                            self.env.error(
                                &expr.span,
                                format!("Cannot negate type '{}'", operand_type.display_name()),
                            );
                        }
                        operand_type
                    }
                    UnaryOp::Not => {
                        if operand_type != Type::Bool {
                            self.env.record_error(CheckerError::RequiresBoolOperand {
                                arity: crate::errors::OperandArity::Single,
                                span: expr.span.clone(),
                            });
                        }
                        Type::Bool
                    }
                    UnaryOp::BitNot => {
                        if !operand_type.is_integer() {
                            self.env.record_error(CheckerError::RequiresIntegerOperand {
                                arity: crate::errors::OperandArity::Single,
                                span: expr.span.clone(),
                            });
                        }
                        Type::Int
                    }
                    UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
                        if !operand_type.is_numeric() {
                            self.env.error(
                                &expr.span,
                                "Increment/decrement requires numeric operand".to_string(),
                            );
                        }
                        // Check that operand is assignable (must be a variable or field)
                        match &operand.kind {
                            ExpressionKind::Identifier(_)
                            | ExpressionKind::Index { .. }
                            | ExpressionKind::FieldAccess { .. } => {}
                            _ => {
                                self.env.error(
                                    &expr.span,
                                    "Increment/decrement requires an assignable operand"
                                        .to_string(),
                                );
                            }
                        }
                        operand_type
                    }
                }
            }

            ExpressionKind::Call {
                callee,
                args,
                type_args,
            } => {
                let callee_type = match &callee.kind {
                    ExpressionKind::FieldAccess { object, field } => {
                        let ty = self.check_field_access(callee, object, field, true);
                        self.sema.expr_types.insert(callee.id, ty.clone());
                        ty
                    }
                    ExpressionKind::OptionalAccess { object, field } => {
                        let ty = self.check_optional_access(callee, object, field, true);
                        self.sema.expr_types.insert(callee.id, ty.clone());
                        ty
                    }
                    _ => self.check_expression(callee),
                };

                // Get function name for generic tracking
                let function_name = if let ExpressionKind::Identifier(name) = &callee.kind {
                    Some(name.clone())
                } else {
                    None
                };

                // Method parameter names/defaults are not part of the erased
                // Function type stored on a field access. Recover them from
                // the impl/declaration metadata so named arguments are bound
                // by declaration name rather than source position.
                let method_call_metadata =
                    if let ExpressionKind::FieldAccess { object, field } = &callee.kind {
                        let owner_name = self
                            .sema
                            .expr_types
                            .get(&object.id)
                            .and_then(|ty| match ty {
                                Type::Struct(name)
                                | Type::Class(name)
                                | Type::Interface(name)
                                | Type::Enum(name) => Some(name.clone()),
                                _ => None,
                            })
                            .or_else(|| match &object.kind {
                                ExpressionKind::Identifier(name) => Some(name.clone()),
                                _ => None,
                            });
                        owner_name.and_then(|owner| {
                            if let Some(method) = self.env.lookup_method(&owner, field) {
                                return Some((
                                    method.params.iter().map(|(name, _)| name.clone()).collect(),
                                    method.default_params.clone(),
                                ));
                            }
                            let names = self.env.declared_method_param_names(&owner, field)?;
                            let defaults = self.env.declared_method_defaults(&owner, field)?;
                            Some((names, defaults))
                        })
                    } else {
                        None
                    };

                // Record call resolution
                let resolution = match &callee.kind {
                    ExpressionKind::Identifier(name) => {
                        Some(crate::sema::CallResolution::Function { name: name.clone() })
                    }
                    ExpressionKind::FieldAccess { object, field } => {
                        if let ExpressionKind::Identifier(type_name) = &object.kind {
                            let resolved_type_name = self
                                .sema
                                .expr_types
                                .get(&object.id)
                                .map(Type::display_name)
                                .unwrap_or_else(|| type_name.clone());
                            let type_receiver = self.env.lookup(type_name).is_none()
                                && (self.env.lookup_type(type_name).is_some()
                                    || self.env.get_impl_methods(type_name).is_some());
                            let has_self = self
                                .env
                                .declared_method_has_self(type_name, field)
                                .or_else(|| {
                                    self.env
                                        .lookup_method(type_name, field)
                                        .map(|method| method.has_self)
                                });
                            if type_receiver && has_self == Some(false) {
                                Some(crate::sema::CallResolution::StaticMethod {
                                    type_name: resolved_type_name,
                                    method_name: field.clone(),
                                })
                            } else {
                                Some(crate::sema::CallResolution::Method {
                                    type_name: resolved_type_name,
                                    method_name: field.clone(),
                                })
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(res) = resolution {
                    self.sema.call_resolution.insert(expr.id, res);
                }

                // Check if this is an instance method call (callee is FieldAccess with implicit self)
                // Static methods (no self) should NOT be treated as method calls for arg counting
                let is_method_call = if let ExpressionKind::FieldAccess { object, field } =
                    &callee.kind
                {
                    let intrinsic_collection_method = self
                        .sema
                        .expr_types
                        .get(&object.id)
                        .is_some_and(|ty| match ty {
                            Type::Array(_) => matches!(field.as_str(), "len" | "push" | "pop"),
                            Type::String => field == "len",
                            _ => false,
                        });
                    // Check if this is a static method call on a type name
                    if intrinsic_collection_method {
                        // Synthetic collection signatures contain only
                        // explicit arguments; there is no `self` slot to
                        // drop before validating this call.
                        false
                    } else if let ExpressionKind::Identifier(identifier_name) = &object.kind {
                        // A type-name receiver is a static method call; the
                        // declared receiver metadata decides. A variable
                        // receiver is an instance method call only when the
                        // field actually resolves to a declared method —
                        // a plain function-typed field is a function call
                        // with no implicit `self` slot to drop.
                        let is_type_receiver = self.env.lookup_type(identifier_name).is_some()
                            || self.env.get_impl_methods(identifier_name).is_some();
                        if is_type_receiver {
                            self.env
                                .declared_method_has_self(identifier_name, field)
                                .or_else(|| {
                                    self.env
                                        .lookup_method(identifier_name, field)
                                        .map(|method| method.has_self)
                                })
                                .unwrap_or(true)
                        } else {
                            self.sema
                                .expr_types
                                .get(&object.id)
                                .and_then(|ty| self.instance_method_type(ty, field).map(|_| true))
                                .unwrap_or(false)
                        }
                    } else {
                        // Instance method call on an expression receiver;
                        // only when the field is a declared method.
                        self.sema
                            .expr_types
                            .get(&object.id)
                            .and_then(|ty| self.instance_method_type(ty, field).map(|_| true))
                            .unwrap_or(false)
                    }
                } else {
                    false // Not a field access, not a method call
                };

                match callee_type {
                    Type::Function {
                        ref params,
                        ref return_type,
                        required_params,
                    } => {
                        // For method calls, the first param is 'self' which is implicit
                        let (min_args, max_args) = if is_method_call && !params.is_empty() {
                            (required_params.saturating_sub(1), params.len() - 1)
                        } else {
                            (required_params, params.len())
                        };

                        if args.len() < min_args {
                            self.env.error(
                                &expr.span,
                                format!(
                                    "Expected at least {} arguments, got {}",
                                    min_args,
                                    args.len()
                                ),
                            );
                        } else if args.len() > max_args {
                            self.env.error(
                                &expr.span,
                                format!(
                                    "Expected at most {} arguments, got {}",
                                    max_args,
                                    args.len()
                                ),
                            );
                        }

                        // For method calls, skip first param (self) when checking arg types
                        let params_to_check = if is_method_call && !params.is_empty() {
                            &params[1..]
                        } else {
                            &params[..]
                        };

                        // Seed generic inference from an explicit turbofish.
                        // For instance methods, only the method-local type
                        // parameters are explicit; owner arguments already came
                        // from the receiver during field resolution.
                        let call_type_params: Vec<String> = match &callee.kind {
                            ExpressionKind::Identifier(name) => self
                                .env
                                .get_generic_function(name)
                                .cloned()
                                .unwrap_or_default(),
                            ExpressionKind::FieldAccess { object, field } => {
                                let owner = self.sema.expr_types.get(&object.id).and_then(|ty| {
                                    self.generic_type_instance(ty)
                                        .map(|instance| instance.base_name.as_str())
                                        .or(match ty {
                                            Type::Struct(name)
                                            | Type::Class(name)
                                            | Type::Enum(name)
                                            | Type::Interface(name) => Some(name.as_str()),
                                            _ => None,
                                        })
                                });
                                owner
                                    .and_then(|owner| self.env.generic_method_params(owner, field))
                                    .map(<[String]>::to_vec)
                                    .unwrap_or_default()
                            }
                            _ => Vec::new(),
                        };
                        let mut call_bindings = HashMap::new();
                        if !type_args.is_empty() {
                            if call_type_params.len() != type_args.len() {
                                self.env.error(
                                    &expr.span,
                                    format!(
                                        "Expected {} type argument{}, got {}",
                                        call_type_params.len(),
                                        if call_type_params.len() == 1 { "" } else { "s" },
                                        type_args.len()
                                    ),
                                );
                            }
                            for (param, type_arg) in call_type_params.iter().zip(type_args) {
                                let resolved = self.resolve_type_expr(type_arg);
                                call_bindings.insert(param.clone(), resolved);
                            }
                        }

                        // Resolve the declared parameter names that line up with
                        // `params_to_check` (self is dropped for method calls), so
                        // named arguments can be matched and reordered by name.
                        let param_names: Option<Vec<String>> = function_name
                            .as_ref()
                            .and_then(|fn_name| self.env.fn_param_names(fn_name).cloned())
                            .or_else(|| {
                                method_call_metadata
                                    .as_ref()
                                    .map(|(names, _)| names.clone())
                            })
                            .map(|names| {
                                if is_method_call && !names.is_empty() {
                                    names[1..].to_vec()
                                } else {
                                    names
                                }
                            });

                        // Per-parameter has-default flags, aligned with
                        // `param_names` (self dropped for method calls).
                        let param_has_default: Option<Vec<bool>> = function_name
                            .as_ref()
                            .and_then(|fn_name| self.env.fn_param_defaults(fn_name).cloned())
                            .or_else(|| {
                                method_call_metadata
                                    .as_ref()
                                    .map(|(_, defaults)| defaults.clone())
                            })
                            .map(|flags| {
                                if is_method_call && !flags.is_empty() {
                                    flags[1..].to_vec()
                                } else {
                                    flags
                                }
                            });

                        // Reorder named arguments into declaration order. Each
                        // entry is the argument bound to that parameter (or `None`
                        // when the slot falls back to its default). Validation
                        // (unknown / duplicate / missing-required) is reported as
                        // errors and we fall back to source order for recovery.
                        let ordered_slots: Vec<Option<&crate::ast::Argument>> =
                            match (&param_names, &param_has_default) {
                                (Some(names), Some(defaults))
                                    if args.iter().any(|a| a.name.is_some()) =>
                                {
                                    self.reorder_named_args(args, names, defaults, &expr.span)
                                        .unwrap_or_else(|| args.iter().map(Some).collect())
                                }
                                _ => args.iter().map(Some).collect(),
                            };

                        for (index, (slot, param_type)) in
                            ordered_slots.iter().zip(params_to_check.iter()).enumerate()
                        {
                            // Defaulted (skipped) slots have no argument to check.
                            let Some(arg) = slot else { continue };
                            let mut arg_type = self.check_expression(&arg.value);
                            self.refine_channel_from_expected(&arg.value, param_type);
                            // `chan()` starts as `Channel<unknown>` and may be
                            // refined by the concrete parameter above. Use the
                            // authoritative post-refinement expression type for
                            // compatibility; comparing the stale local copy
                            // would reject the very call that inferred it.
                            if let Some(refined) = self.sema.expr_types.get(&arg.value.id) {
                                arg_type = refined.clone();
                            }
                            let inference_ok =
                                self.infer_type_bindings(param_type, &arg_type, &mut call_bindings);
                            let concrete_param = self.substitute_type(param_type, &call_bindings);
                            let erased_channel_builtin_receiver = index == 0
                                && matches!(
                                    function_name.as_deref(),
                                    Some("send" | "recv" | "close")
                                )
                                && matches!(&arg_type, Type::Channel(_))
                                && matches!(
                                    &concrete_param,
                                    Type::Channel(element)
                                        if element.contains_unresolved_storage_type()
                                );
                            if !inference_ok
                                || (!erased_channel_builtin_receiver
                                    && !self.expression_compatible(
                                        &arg.value,
                                        &arg_type,
                                        &concrete_param,
                                    ))
                            {
                                self.record_interface_compatibility_error(
                                    &arg_type,
                                    &concrete_param,
                                    &arg.span,
                                );
                                self.env.record_error(CheckerError::TypeMismatchContext {
                                    context: TypeContext::Argument,
                                    expected: concrete_param,
                                    got: arg_type.clone(),
                                    span: arg.span.clone(),
                                });
                            }
                        }

                        if matches!(function_name.as_deref(), Some("push")) {
                            if let [receiver, value] = args.as_slice() {
                                self.refine_array_from_push(&receiver.value, &value.value);
                            }
                        } else if let ExpressionKind::FieldAccess { object, field } = &callee.kind {
                            if field == "push" {
                                if let [value] = args.as_slice() {
                                    self.refine_array_from_push(object, &value.value);
                                }
                            }
                        }

                        if matches!(function_name.as_deref(), Some("send")) {
                            if let [receiver, value] = args.as_slice() {
                                self.check_send_channel_types(&receiver.value, &value.value);
                            }
                        }

                        // Record generic instantiation if this is a generic function
                        if let Some(ref fn_name) = function_name {
                            if let Some(params) = self.env.get_generic_function(fn_name).cloned() {
                                let inferred_types: Vec<Type> = params
                                    .iter()
                                    .filter_map(|param| call_bindings.get(param).cloned())
                                    .collect();
                                if inferred_types.len() == params.len() {
                                    let instantiation =
                                        GenericInstantiation::new(fn_name.clone(), &inferred_types);
                                    self.generic_instantiations.insert(instantiation);
                                }
                            }
                        }

                        // `pop` is polymorphic over a statically known array:
                        // the global builtin is registered as `Any` so it can
                        // also accept dynamic arrays, but a typed array must
                        // retain its element type and expose the specified
                        // `T?` result.  Dynamic `Any` arrays stay `Any`.
                        if matches!(function_name.as_deref(), Some("pop")) {
                            if let Some(receiver) = args.first() {
                                if let Some(Type::Array(inner)) =
                                    self.sema.expr_types.get(&receiver.value.id)
                                {
                                    return Type::Optional(inner.clone());
                                }
                            }
                        }

                        if matches!(function_name.as_deref(), Some("recv")) {
                            args.first()
                                .and_then(|receiver| self.channel_receive_type(&receiver.value))
                                .unwrap_or_else(|| return_type.as_ref().clone())
                        } else {
                            self.substitute_type(return_type, &call_bindings)
                        }
                    }
                    Type::Unknown => Type::Unknown,
                    _ => {
                        self.env.record_error(CheckerError::NotAFunction {
                            ty: callee_type,
                            span: expr.span.clone(),
                        });
                        Type::Unknown
                    }
                }
            }

            ExpressionKind::FieldAccess { object, field } => {
                self.check_field_access(expr, object, field, false)
            }

            ExpressionKind::OptionalAccess { object, field } => {
                self.check_optional_access(expr, object, field, false)
            }

            ExpressionKind::Index { object, index } => {
                let obj_type = self.check_expression(object);
                let index_type = self.check_expression(index);

                match obj_type {
                    Type::Array(elem_type) => {
                        if !index_type.is_integer() {
                            self.env.record_error(CheckerError::MustBeInteger {
                                context: IntContext::ArrayIndex,
                                span: expr.span.clone(),
                            });
                        }
                        *elem_type
                    }
                    Type::Map(_, value_type) => *value_type,
                    Type::Tuple(element_types) => match &index.kind {
                        ExpressionKind::IntLiteral(position) if *position >= 0 => element_types
                            .get(*position as usize)
                            .cloned()
                            .unwrap_or_else(|| {
                                self.env.record_error(CheckerError::GenericError {
                                    message: format!(
                                        "tuple of length {} has no position {}",
                                        element_types.len(),
                                        position
                                    ),
                                    span: index.span.clone(),
                                });
                                Type::Unknown
                            }),
                        _ => {
                            self.env.record_error(CheckerError::GenericError {
                                message: "tuple index must be a non-negative integer literal"
                                    .to_string(),
                                span: index.span.clone(),
                            });
                            Type::Unknown
                        }
                    },
                    Type::String => {
                        if !index_type.is_integer() {
                            self.env.record_error(CheckerError::MustBeInteger {
                                context: IntContext::StringIndex,
                                span: expr.span.clone(),
                            });
                        }
                        // String indexing follows the VM's observable value:
                        // one Unicode scalar encoded as a one-character
                        // string. Character literals remain integer-like
                        // `char` values and are deliberately distinct.
                        Type::String
                    }
                    Type::Unknown => Type::Unknown,
                    // Allow indexing Any type (for json_parse results and other dynamic values)
                    Type::Any => Type::Any,
                    _ => {
                        self.env.record_error(CheckerError::CannotIndex {
                            ty: obj_type,
                            span: expr.span.clone(),
                        });
                        Type::Unknown
                    }
                }
            }

            ExpressionKind::Array(elements) => {
                if elements.is_empty() {
                    Type::Array(Box::new(Type::Unknown))
                } else {
                    let element_types: Vec<Type> = elements
                        .iter()
                        .map(|element| self.check_expression(element))
                        .collect();
                    let inferred_type = self
                        .common_class_type(&element_types)
                        .unwrap_or_else(|| element_types[0].clone());
                    for (elem, elem_type) in elements.iter().zip(element_types.iter()).skip(1) {
                        if !self.types_compatible(elem_type, &inferred_type) {
                            self.env.record_error(CheckerError::TypeMismatchContext {
                                context: TypeContext::ArrayElement,
                                expected: inferred_type.clone(),
                                got: elem_type.clone(),
                                span: elem.span.clone(),
                            });
                        }
                    }
                    Type::Array(Box::new(inferred_type))
                }
            }

            ExpressionKind::Tuple(elements) => {
                let types: Vec<_> = elements.iter().map(|e| self.check_expression(e)).collect();
                Type::Tuple(types)
            }

            ExpressionKind::Map(entries) => {
                if entries.is_empty() {
                    Type::Map(Box::new(Type::Unknown), Box::new(Type::Unknown))
                } else {
                    let (first_key, first_value) = &entries[0];
                    let key_type = self.check_expression(first_key);
                    let value_type = self.check_expression(first_value);

                    for (k, v) in entries.iter().skip(1) {
                        let kt = self.check_expression(k);
                        let vt = self.check_expression(v);
                        if !self.types_compatible(&kt, &key_type) {
                            self.env.record_error(CheckerError::MapEntryTypeMismatch {
                                entry: crate::errors::MapEntry::Key,
                                span: k.span.clone(),
                            });
                        }
                        if !self.types_compatible(&vt, &value_type) {
                            self.env.record_error(CheckerError::MapEntryTypeMismatch {
                                entry: crate::errors::MapEntry::Value,
                                span: v.span.clone(),
                            });
                        }
                    }

                    Type::Map(Box::new(key_type), Box::new(value_type))
                }
            }

            ExpressionKind::Lambda { params, body } => {
                self.env.push_scope();

                let param_types: Vec<_> = params
                    .iter()
                    .map(|p| {
                        let ty = self.resolve_type_expr(&p.type_ann);
                        let sym_id = self.env.define(Symbol {
                            id: SymbolId(0),
                            name: p.name.clone(),
                            ty: ty.clone(),
                            mutable: false,
                            kind: SymbolKind::Parameter,
                        });
                        self.record_decl(
                            sym_id,
                            &p.name,
                            ty.clone(),
                            crate::sema::SymbolKind::Parameter,
                            p.id,
                        );
                        ty
                    })
                    .collect();

                let mut return_type = self.check_expression(body);
                // A block body is checked as a statement sequence, which has no
                // value, so `check_expression` reports `void`. What the lambda
                // actually yields is what its `return` gives back — without this
                // `|| { return 1 }` would be typed `fn() -> void`, and calling it
                // for a value would look like a type error.
                if matches!(return_type, Type::Void) {
                    if let ExpressionKind::Block(block) = &body.kind {
                        if let Some(ty) = self.block_return_type(block) {
                            return_type = ty;
                        }
                    }
                }
                self.env.pop_scope();

                Type::Function {
                    params: param_types,
                    return_type: Box::new(return_type),
                    required_params: 0,
                }
            }

            ExpressionKind::IfExpr {
                condition,
                then_expr,
                else_expr,
            } => {
                let cond_type = self.check_expression(condition);
                if cond_type != Type::Bool {
                    self.env.record_error(CheckerError::ConditionMustBeBool {
                        got: None,
                        span: expr.span.clone(),
                    });
                }

                let then_type = self.check_expression(then_expr);
                let else_type = self.check_expression(else_expr);

                if !self.types_compatible(&then_type, &else_type) {
                    self.env.error(
                        &expr.span,
                        format!(
                            "If expression branches have incompatible types: {:?} and {:?}",
                            then_type, else_type
                        ),
                    );
                }

                then_type
            }

            ExpressionKind::Match { subject, arms } => {
                let subject_type = self.check_expression(subject);

                if arms.is_empty() {
                    self.env.error(
                        &expr.span,
                        "Match expression must have at least one arm".to_string(),
                    );
                    return Type::Unknown;
                }

                let mut first_arm_type: Option<Type> = None;

                for arm in arms {
                    // Create a new scope for pattern bindings
                    self.env.push_scope();

                    // Bind pattern variables with the subject type
                    self.bind_pattern_variables(&arm.pattern, &subject_type);

                    // Check guard if present
                    if let Some(guard) = &arm.guard {
                        let guard_type = self.check_expression(guard);
                        if guard_type != Type::Bool {
                            self.env.error(
                                &guard.span,
                                format!("Guard must be bool, got {:?}", guard_type),
                            );
                        }
                    }

                    // Check body
                    let arm_type = self.check_expression(&arm.body);

                    self.env.pop_scope();

                    if let Some(ref first) = first_arm_type {
                        if !self.types_compatible(&arm_type, first) {
                            self.env.record_error(CheckerError::TypeMismatchContext {
                                context: TypeContext::MatchArm,
                                expected: first.clone(),
                                got: arm_type.clone(),
                                span: arm.span.clone(),
                            });
                        }
                    } else {
                        first_arm_type = Some(arm_type);
                    }
                }

                self.check_match_exhaustiveness(&subject_type, arms, &expr.span);

                first_arm_type.unwrap_or(Type::Unknown)
            }

            ExpressionKind::Range { start, end, .. } => {
                if start.is_none() || end.is_none() {
                    self.env.error(
                        &expr.span,
                        "Open-ended range expressions are not supported".to_string(),
                    );
                }
                if let Some(s) = start {
                    let st = self.check_expression(s);
                    if !st.is_integer() {
                        self.env.record_error(CheckerError::MustBeInteger {
                            context: IntContext::RangeStart,
                            span: expr.span.clone(),
                        });
                    }
                }
                if let Some(e) = end {
                    let et = self.check_expression(e);
                    if !et.is_integer() {
                        self.env.record_error(CheckerError::MustBeInteger {
                            context: IntContext::RangeEnd,
                            span: expr.span.clone(),
                        });
                    }
                }
                Type::Struct(BUILTIN_RANGE_TYPE.to_string())
            }

            ExpressionKind::Cast {
                expr: inner,
                type_expr,
            } => {
                let source = self.check_expression(inner);
                let target = self.resolve_type_expr(type_expr);
                if !self.cast_compatible(&source, &target) {
                    self.env.record_error(CheckerError::GenericError {
                        message: format!(
                            "Cannot cast '{}' to '{}'",
                            source.display_name(),
                            target.display_name()
                        ),
                        span: expr.span.clone(),
                    });
                }
                target
            }

            ExpressionKind::TypeCheck {
                expr: inner,
                type_expr,
            } => {
                self.check_expression(inner);
                // Resolve the target through the same semantic path as every
                // other type annotation.  Besides making aliases, generic
                // applications, and nominal kinds available to consumers,
                // this records the precise UnknownType diagnostic instead of
                // allowing an unresolved target to reach code generation as
                // a coarse runtime kind.
                let target = self.resolve_type_expr(type_expr);
                self.sema.type_check_targets.insert(expr.id, target);
                Type::Bool
            }

            ExpressionKind::Assign { target, value } => {
                let target_type = self.check_expression(target);
                let value_type = self.check_expression(value);
                let unresolved_channel_rebinding =
                    self.is_unresolved_channel_rebinding(&target_type, &value_type, value);

                let (indexed_storage, mutable_target) =
                    self.check_assign_target(target, &expr.span);

                let compatible = if unresolved_channel_rebinding {
                    true
                } else if indexed_storage {
                    self.storage_value_compatible(&value_type, &target_type)
                } else {
                    self.expression_compatible(value, &value_type, &target_type)
                };
                if !compatible {
                    self.record_interface_compatibility_error(
                        &value_type,
                        &target_type,
                        &expr.span,
                    );
                    self.env.record_error(CheckerError::TypeMismatchContext {
                        context: TypeContext::Assignment,
                        expected: target_type.clone(),
                        got: value_type,
                        span: expr.span.clone(),
                    });
                }

                if compatible && mutable_target && unresolved_channel_rebinding {
                    self.rebind_unresolved_channel_alias(target, value);
                }

                Type::Void
            }

            ExpressionKind::CompoundAssign { target, op, value } => {
                let target_type = self.check_expression(target);
                let value_type = self.check_expression(value);

                let (indexed_storage, _mutable_target) =
                    self.check_assign_target(target, &expr.span);

                let result_type = self.check_binary_op(&target_type, *op, &value_type, &expr.span);

                let compatible = if indexed_storage {
                    self.storage_value_compatible(&result_type, &target_type)
                } else {
                    self.types_compatible(&result_type, &target_type)
                };
                if !compatible {
                    self.env
                        .record_error(CheckerError::CompoundAssignmentTypeMismatch {
                            span: expr.span.clone(),
                        });
                }

                Type::Void
            }

            ExpressionKind::Block(block) => {
                self.env.push_scope();

                let mut last_type = Type::Void;
                for stmt in &block.statements {
                    self.check_statement(stmt);
                    // Last expression becomes block value
                    if let StatementKind::Expression(expr) = &stmt.kind {
                        last_type = self.check_expression(expr);
                    } else {
                        last_type = Type::Void;
                    }
                }

                self.env.pop_scope();
                last_type
            }

            ExpressionKind::Spawn(inner) => {
                self.check_expression(inner);
                // Spawn returns a fiber handle
                Type::Any // Fiber type would be defined properly
            }

            ExpressionKind::Select(arms) => {
                // Check each arm's channel and body. A recv arm may bind a
                // variable (`v = <-ch`) that must be in scope inside the arm
                // body; give each arm its own scope so the binding does not leak.
                let mut result_type: Option<Type> = None;
                for arm in arms {
                    self.env.push_scope();
                    match &arm.kind {
                        SelectArmKind::Recv { channel, variable } => {
                            let channel_type = self.check_expression(channel);
                            if let Some(name) = variable {
                                // The recv binder has no dedicated AST node, so
                                // we cannot record a declaration site. Uses
                                // inside the arm body still resolve to this id
                                // via the identifier-use path.
                                let binder_type = match channel_type {
                                    Type::Channel(element) => *element,
                                    Type::Unknown => Type::Unknown,
                                    _ => Type::Any,
                                };
                                self.env.define(Symbol {
                                    id: SymbolId(0),
                                    name: name.clone(),
                                    ty: binder_type,
                                    mutable: false,
                                    kind: SymbolKind::Variable,
                                });
                            }
                        }
                        SelectArmKind::Send { channel, value } => {
                            self.check_expression(channel);
                            self.check_expression(value);
                            self.check_send_channel_types(channel, value);
                        }
                        SelectArmKind::Default => {}
                    }
                    let arm_type = self.check_expression(&arm.body);
                    let arm_terminates = self.expression_definitely_terminates(&arm.body);
                    self.env.pop_scope();

                    if arm_terminates {
                        continue;
                    }

                    if let Some(current) = &result_type {
                        let value_void_mismatch =
                            matches!(current, Type::Void) != matches!(arm_type, Type::Void);
                        if value_void_mismatch || !self.types_compatible(&arm_type, current) {
                            self.env.error(
                                &arm.span,
                                format!(
                                    "Select arm type mismatch: expected '{}', got '{}'",
                                    current.display_name(),
                                    arm_type.display_name()
                                ),
                            );
                        }

                        // Keep one contextual result type for native lowering.
                        // Dynamic values and optional values must win over a
                        // concrete first arm, and numeric mixed arms use the
                        // wider float representation regardless of source order.
                        if matches!(current, Type::Void | Type::Null)
                            || matches!(arm_type, Type::Any | Type::Optional(_))
                            || (matches!(current, Type::Int) && matches!(arm_type, Type::Float))
                        {
                            result_type = Some(arm_type);
                        } else if matches!(current, Type::Any)
                            || matches!(current, Type::Optional(_))
                            || (matches!(current, Type::Float) && matches!(arm_type, Type::Int))
                        {
                            // Keep the already selected dynamic/optional/wider
                            // type. This branch is intentionally explicit so a
                            // later incompatible arm cannot silently replace it.
                        }
                    } else {
                        result_type = Some(arm_type);
                    }
                }
                result_type.unwrap_or(Type::Void)
            }

            ExpressionKind::StructLiteral { name, fields } => {
                if let Some(type_name) = name {
                    self.check_named_aggregate_literal(expr, type_name, fields)
                } else {
                    // Anonymous struct
                    for (_, value) in fields {
                        self.check_expression(value);
                    }
                    Type::Unknown
                }
            }

            ExpressionKind::EnumVariant {
                enum_name,
                variant_name,
            } => {
                // Look up the enum type
                if let Some(type_def) = self.env.lookup_type(enum_name).cloned() {
                    if let TypeDefKind::Enum { variants } = type_def.kind {
                        // Find the variant
                        if let Some((_, field_types)) = variants
                            .iter()
                            .find(|(name, _)| name == variant_name)
                            .cloned()
                        {
                            // Special case for Result type - return Type::Result instead of Type::Enum
                            let return_type = if enum_name == "Result" {
                                Type::Result {
                                    ok_type: Box::new(Type::Any),
                                    err_type: Box::new(Type::Any),
                                }
                            } else if !field_types.is_empty() {
                                let generic_params = self
                                    .env
                                    .generic_type_params(enum_name)
                                    .map(<[String]>::to_vec)
                                    .unwrap_or_default();
                                if generic_params.is_empty() {
                                    Type::Enum(enum_name.clone())
                                } else {
                                    self.make_generic_type(
                                        enum_name,
                                        generic_params.into_iter().map(Type::TypeParam).collect(),
                                    )
                                }
                            } else {
                                Type::Enum(enum_name.clone())
                            };

                            if field_types.is_empty() {
                                // Unit variant (no data) - returns the enum type directly
                                return_type
                            } else {
                                // Data variant - returns a constructor function
                                // Option::Some is fn(T) -> Option<T>
                                // Result::Ok is fn(T) -> Result<T, E>
                                Type::Function {
                                    required_params: field_types.len(),
                                    params: field_types,
                                    return_type: Box::new(return_type),
                                }
                            }
                        } else {
                            let suggestion = best_suggestion(
                                variant_name,
                                variants.iter().map(|(name, _)| name.as_str()),
                            );
                            self.env.record_error(CheckerError::UnknownEnumVariant {
                                variant: variant_name.clone(),
                                enum_name: enum_name.clone(),
                                span: expr.span.clone(),
                                suggestion,
                            });
                            Type::Unknown
                        }
                    } else {
                        self.env.record_error(CheckerError::NotAnEnum {
                            type_name: enum_name.clone(),
                            span: expr.span.clone(),
                        });
                        Type::Unknown
                    }
                } else {
                    let suggestion = self.suggest_enum_name(enum_name);
                    self.env.record_error(CheckerError::UnknownEnum {
                        name: enum_name.clone(),
                        span: expr.span.clone(),
                        suggestion,
                    });
                    Type::Unknown
                }
            }

            ExpressionKind::Path { segments } => {
                // Handle qualified paths like module::function
                if let Some(last) = segments.last() {
                    // Try to resolve as identifier
                    if let Some(sym) = self.env.lookup(last) {
                        sym.ty.clone()
                    } else {
                        self.env
                            .error(&expr.span, format!("Unknown path: {}", segments.join("::")));
                        Type::Unknown
                    }
                } else {
                    Type::Unknown
                }
            }

            ExpressionKind::Try(inner) => {
                // Try expression unwraps Optional or Result types
                let inner_type = self.check_expression(inner);
                match &inner_type {
                    Type::Optional(inner) => (**inner).clone(),
                    Type::Result { ok_type, err_type } => {
                        // Check that we're in a function that returns a compatible Result
                        if let Some(ref ret_type) = self.current_function_return_type {
                            match ret_type {
                                Type::Result {
                                    err_type: ret_err, ..
                                } => {
                                    if !self.types_compatible(err_type, ret_err) {
                                        self.env.error(
                                            &expr.span,
                                            format!(
                                                "Cannot propagate error: function returns Result<_, {}> but expression has Result<_, {}>",
                                                ret_err.display_name(),
                                                err_type.display_name()
                                            ),
                                        );
                                    }
                                }
                                _ => {
                                    self.env.error(
                                        &expr.span,
                                        format!(
                                            "Cannot use ? operator: function does not return Result type (returns {})",
                                            ret_type.display_name()
                                        ),
                                    );
                                }
                            }
                        } else {
                            self.env.error(
                                &expr.span,
                                "Cannot use ? operator outside of a function".to_string(),
                            );
                        }
                        (**ok_type).clone()
                    }
                    _ => {
                        self.env.error(
                            &expr.span,
                            format!(
                                "Cannot use ? operator on type '{}': expected Optional or Result",
                                inner_type.display_name()
                            ),
                        );
                        Type::Unknown
                    }
                }
            }

            ExpressionKind::MethodCall {
                receiver,
                method,
                args,
                type_args,
            } => {
                let receiver_type = self.check_expression(receiver);
                // Validate any explicit method type arguments (turbofish,
                // e.g. `xs.collect::<int>()`). Generics are erased, so these
                // resolve to TypeParam/concrete types but otherwise have no
                // effect on the (dynamic) result type. We resolve them only to
                // surface genuinely unknown type names.
                for ty in type_args {
                    let _ = self.resolve_type_expr(ty);
                }
                // Check arguments
                for arg in args {
                    self.check_expression(&arg.value);
                }
                if method == "push" {
                    if let [value] = args.as_slice() {
                        self.refine_array_from_push(receiver, &value.value);
                    }
                }
                // Proper method resolution would refine this; the dynamic VM
                // tolerates Any here.
                let _ = (receiver_type, method);
                Type::Any
            }
        }
    }

    /// Bind pattern variables to the environment with their types
    /// Enforce exhaustiveness for `match` expressions whose scrutinee is a
    /// known, closed enum. A wildcard `_` or a bare variable / `@`-binding arm
    /// (with no sub-structure) is a catch-all and makes the match exhaustive.
    /// Non-enum scrutinees (ints, strings, tuples, structs, ...) are not checked
    /// here, so this never false-positives on them.
    pub(super) fn check_match_exhaustiveness(
        &mut self,
        subject_type: &Type,
        arms: &[MatchArm],
        span: &Span,
    ) {
        // Only enforce for enum scrutinees with a known, closed variant set.
        let enum_name = match subject_type {
            Type::Enum(name) => self
                .sema
                .generic_type_instances
                .get(name)
                .map(|instance| instance.base_name.clone())
                .unwrap_or_else(|| name.clone()),
            _ => return,
        };
        let all_variants: Vec<String> = match self.env.lookup_type(&enum_name) {
            Some(td) => match &td.kind {
                TypeDefKind::Enum { variants } => variants.iter().map(|(n, _)| n.clone()).collect(),
                _ => return,
            },
            None => return,
        };

        let mut covered: HashSet<String> = HashSet::new();
        for arm in arms {
            // A guarded arm never guarantees coverage of its variant.
            if arm.guard.is_some() {
                continue;
            }
            if Self::pattern_is_catch_all(&arm.pattern) {
                // Catch-all arm: the match is exhaustive regardless of variants.
                return;
            }
            Self::collect_covered_variants(&arm.pattern, &enum_name, &mut covered);
        }

        let missing: Vec<String> = all_variants
            .into_iter()
            .filter(|v| !covered.contains(v))
            .collect();

        if !missing.is_empty() {
            self.env.record_error(CheckerError::NonExhaustiveMatch {
                enum_name,
                missing,
                span: span.clone(),
            });
        }
    }

    /// Validate an assignment target for both `=` and compound assignments (`+=`, etc.).
    /// Returns `(indexed_storage, mutable_target)`.
    pub(super) fn check_assign_target(
        &mut self,
        target: &Expression,
        assign_span: &Span,
    ) -> (bool, bool) {
        let indexed_storage = match &target.kind {
            ExpressionKind::Index { object, .. } => match self.sema.expr_types.get(&object.id) {
                Some(Type::Tuple(_)) => {
                    self.env.error(
                        &target.span,
                        "Cannot assign to tuple index; tuples are immutable".to_string(),
                    );
                    false
                }
                Some(Type::Array(_) | Type::Map(_, _)) => true,
                _ => false,
            },
            _ => false,
        };

        let mut mutable_target = true;
        if let ExpressionKind::Identifier(name) = &target.kind {
            if let Some(symbol) = self.env.lookup(name) {
                if !symbol.mutable {
                    mutable_target = false;
                    self.env.error(
                        assign_span,
                        format!("Cannot assign to immutable variable: {}", name),
                    );
                }
            }
        }

        (indexed_storage, mutable_target)
    }

    /// Type-check a binary operator given already-checked operand types.
    pub(super) fn check_binary_op(
        &mut self,
        left_type: &Type,
        op: BinaryOp,
        right_type: &Type,
        span: &Span,
    ) -> Type {
        match op {
            BinaryOp::Add
            | BinaryOp::Sub
            | BinaryOp::Mul
            | BinaryOp::Div
            | BinaryOp::Mod
            | BinaryOp::Pow => {
                // String concatenation is always allowed (toString works on any type)
                if op == BinaryOp::Add && *left_type == Type::String {
                    Type::String
                // Untyped (Any) operand: permissive — the tagged dynamic VM
                // dispatches at runtime. Concatenate if the other side is a
                // String, otherwise the result is Any.
                } else if *left_type == Type::Any || *right_type == Type::Any {
                    if op == BinaryOp::Add && *right_type == Type::String {
                        Type::String
                    } else {
                        Type::Any
                    }
                // Bound-aware: a `Numeric`-bounded type parameter may use
                // arithmetic. The result keeps the generic type so that
                // `fn add<T: Numeric>(a: T, b: T) -> T { return a + b }`
                // checks against its declared return type.
                } else if self.type_param_satisfies_any_bound(left_type, &["Numeric"])
                    && (right_type == left_type
                        || self.type_param_satisfies_any_bound(right_type, &["Numeric"])
                        || right_type.is_numeric())
                {
                    left_type.clone()
                } else if self.type_param_satisfies_any_bound(right_type, &["Numeric"])
                    && left_type.is_numeric()
                {
                    right_type.clone()
                // Reject unconstrained (or non-Numeric) type parameters for arithmetic
                } else if self.is_unsatisfied_type_param(left_type, &["Numeric"])
                    || self.is_unsatisfied_type_param(right_type, &["Numeric"])
                {
                    self.env.error(
                        span,
                        format!(
                            "Cannot use {:?} on unconstrained generic type. Add a numeric constraint or use concrete types.",
                            op
                        ),
                    );
                    Type::Unknown
                } else if left_type.is_numeric() && right_type.is_numeric() {
                    if *left_type == Type::Float || *right_type == Type::Float {
                        Type::Float
                    } else {
                        Type::Int
                    }
                } else {
                    self.env.error(
                        span,
                        format!(
                            "Invalid operand types for {:?}: {:?} and {:?}",
                            op, left_type, right_type
                        ),
                    );
                    Type::Unknown
                }
            }
            BinaryOp::Eq | BinaryOp::Ne => {
                if !self.equality_compatible(left_type, right_type) {
                    self.env.error(
                        span,
                        format!(
                            "Cannot compare values of type '{}' and '{}' for equality",
                            left_type.display_name(),
                            right_type.display_name()
                        ),
                    );
                }
                Type::Bool
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                // Bound-aware: a `Comparable` (or `Ord`) bounded type
                // parameter may use ordering comparisons.
                let ordering_bounds = ["Comparable", "Ord"];
                let left_ordered = self.type_param_satisfies_any_bound(left_type, &ordering_bounds);
                let right_ordered =
                    self.type_param_satisfies_any_bound(right_type, &ordering_bounds);

                if *left_type == Type::Any || *right_type == Type::Any {
                    // Untyped (Any) operand: permissive dynamic comparison.
                } else if left_ordered || right_ordered {
                    // Permitted: at least one operand is an ordering-bounded
                    // type parameter. The other must be compatible (the same
                    // type parameter or numeric).
                } else if self.is_unsatisfied_type_param(left_type, &ordering_bounds)
                    || self.is_unsatisfied_type_param(right_type, &ordering_bounds)
                {
                    self.env.error(
                        span,
                        format!(
                            "Cannot use {:?} on unconstrained generic type. Add a Comparable constraint.",
                            op
                        ),
                    );
                } else if !left_type.is_numeric() || !right_type.is_numeric() {
                    self.env.error(
                        span,
                        format!(
                            "Comparison requires numeric types, got {:?} and {:?}",
                            left_type, right_type
                        ),
                    );
                }
                Type::Bool
            }
            BinaryOp::And | BinaryOp::Or => {
                // Untyped (Any) operands are permitted (dynamic dispatch).
                let left_ok = *left_type == Type::Bool || *left_type == Type::Any;
                let right_ok = *right_type == Type::Bool || *right_type == Type::Any;
                if !left_ok || !right_ok {
                    self.env.record_error(CheckerError::RequiresBoolOperand {
                        arity: crate::errors::OperandArity::Multiple,
                        span: span.clone(),
                    });
                }
                Type::Bool
            }
            BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor
            | BinaryOp::Shl
            | BinaryOp::Shr
            | BinaryOp::UShr => {
                // Bound-aware: a `Numeric`-bounded type parameter may use
                // bitwise operators.
                let bitwise_bounds = ["Numeric"];
                let left_ok = self.type_param_satisfies_any_bound(left_type, &bitwise_bounds);
                let right_ok = self.type_param_satisfies_any_bound(right_type, &bitwise_bounds);

                if *left_type == Type::Any || *right_type == Type::Any {
                    // Untyped (Any) operand: permissive — dynamic dispatch.
                    Type::Int
                } else if left_ok {
                    // Preserve the Numeric-bounded type parameter so
                    // `fn mask<T: Numeric>(a: T, b: T) -> T { return a & b }`
                    // checks against its declared return type.
                    left_type.clone()
                } else if right_ok && left_type.is_integer() {
                    right_type.clone()
                } else if self.is_unsatisfied_type_param(left_type, &bitwise_bounds)
                    || self.is_unsatisfied_type_param(right_type, &bitwise_bounds)
                {
                    self.env.error(
                        span,
                        "Cannot use bitwise operators on unconstrained generic types".to_string(),
                    );
                    Type::Int
                } else if !left_type.is_integer() || !right_type.is_integer() {
                    self.env.record_error(CheckerError::RequiresIntegerOperand {
                        arity: crate::errors::OperandArity::Multiple,
                        span: span.clone(),
                    });
                    Type::Int
                } else {
                    Type::Int
                }
            }
            BinaryOp::NullCoalesce => {
                // `T? ?? fallback` yields `T`, not merely the fallback's
                // concrete subtype. This matters when `T` is an
                // interface: the present and fallback branches must
                // agree on the interface representation.
                let result = match left_type {
                    Type::Optional(inner) => (**inner).clone(),
                    Type::Null => right_type.clone(),
                    Type::Any => Type::Any,
                    other => other.clone(),
                };
                if !self.types_compatible(right_type, &result) {
                    self.env.error(
                        span,
                        format!(
                            "Null-coalescing fallback has type '{}', expected '{}'",
                            right_type.display_name(),
                            result.display_name()
                        ),
                    );
                }
                result
            }
        }
    }

    pub(super) fn resolve_type_expr(&mut self, type_expr: &TypeExpr) -> Type {
        match &type_expr.kind {
            // Un-annotated parameter: accept any argument, dynamically typed.
            TypeExprKind::Infer => Type::Any,
            TypeExprKind::Named(name) => {
                match name.as_str() {
                    "int" => Type::Int,
                    "float" => Type::Float,
                    "bool" => Type::Bool,
                    "string" => Type::String,
                    "char" => Type::Char,
                    "any" => Type::Any,
                    "void" => Type::Void,
                    // Sized integer types
                    "int8" => Type::Int8,
                    "int16" => Type::Int16,
                    "int32" => Type::Int32,
                    "int64" => Type::Int64,
                    "uint8" | "byte" => Type::UInt8,
                    "uint16" => Type::UInt16,
                    "uint32" => Type::UInt32,
                    "uint64" => Type::UInt64,
                    "_" => self.env.fresh_type_var(),
                    "Self" => {
                        // Self refers to the current struct/class being defined
                        if let Some(name) = self.current_type_name.clone() {
                            self.current_owner_type(&name)
                        } else {
                            self.env.error(
                                &type_expr.span,
                                "Self can only be used inside a type".to_string(),
                            );
                            Type::Unknown
                        }
                    }
                    other => {
                        // Check if it's a type parameter (generic type like T, U)
                        if self.current_type_params.contains_key(other) {
                            Type::TypeParam(other.to_string())
                        } else if let Some(type_def) = self.env.lookup_type(other) {
                            // Return the correct Type variant based on kind
                            match &type_def.kind {
                                TypeDefKind::Class { .. } => Type::Class(other.to_string()),
                                TypeDefKind::Struct { .. } => Type::Struct(other.to_string()),
                                TypeDefKind::Enum { .. } => Type::Enum(other.to_string()),
                                TypeDefKind::Interface { .. } => Type::Interface(other.to_string()),
                                TypeDefKind::Alias(ty) => ty.clone(),
                            }
                        } else {
                            let suggestion = self.suggest_type_name(other);
                            self.env.record_error(CheckerError::UnknownType {
                                name: other.to_string(),
                                span: type_expr.span.clone(),
                                suggestion,
                            });
                            Type::Unknown
                        }
                    }
                }
            }
            TypeExprKind::Generic { name, args } => {
                let resolved_args: Vec<_> =
                    args.iter().map(|a| self.resolve_type_expr(a)).collect();

                match name.as_str() {
                    "List" | "Array" => {
                        if resolved_args.len() == 1 {
                            Type::Array(Box::new(resolved_args[0].clone()))
                        } else {
                            self.env.error(
                                &type_expr.span,
                                "Array takes one type argument".to_string(),
                            );
                            Type::Unknown
                        }
                    }
                    "Map" => {
                        if resolved_args.len() == 2 {
                            Type::Map(
                                Box::new(resolved_args[0].clone()),
                                Box::new(resolved_args[1].clone()),
                            )
                        } else {
                            self.env
                                .error(&type_expr.span, "Map takes two type arguments".to_string());
                            Type::Unknown
                        }
                    }
                    "Result" => {
                        if resolved_args.len() == 2 {
                            Type::Result {
                                ok_type: Box::new(resolved_args[0].clone()),
                                err_type: Box::new(resolved_args[1].clone()),
                            }
                        } else {
                            self.env.error(
                                &type_expr.span,
                                "Result takes two type arguments: Result<OkType, ErrType>"
                                    .to_string(),
                            );
                            Type::Unknown
                        }
                    }
                    "Channel" => {
                        if resolved_args.len() == 1 {
                            Type::Channel(Box::new(resolved_args[0].clone()))
                        } else {
                            self.env.error(
                                &type_expr.span,
                                "Channel takes one type argument".to_string(),
                            );
                            Type::Unknown
                        }
                    }
                    _ => {
                        let Some(params) =
                            self.env.generic_type_params(name).map(<[String]>::to_vec)
                        else {
                            self.env.error(
                                &type_expr.span,
                                format!("Type '{}' is not a generic type", name),
                            );
                            return Type::Unknown;
                        };
                        if params.len() != resolved_args.len() {
                            self.env.error(
                                &type_expr.span,
                                format!(
                                    "Type '{}' expects {} type argument{}, got {}",
                                    name,
                                    params.len(),
                                    if params.len() == 1 { "" } else { "s" },
                                    resolved_args.len()
                                ),
                            );
                            Type::Unknown
                        } else {
                            self.make_generic_type(name, resolved_args)
                        }
                    }
                }
            }
            TypeExprKind::Optional(inner) => {
                Type::Optional(Box::new(self.resolve_type_expr(inner)))
            }
            TypeExprKind::Function {
                params,
                return_type,
            } => {
                let param_types: Vec<_> =
                    params.iter().map(|p| self.resolve_type_expr(p)).collect();
                let ret = self.resolve_type_expr(return_type);
                Type::Function {
                    params: param_types,
                    return_type: Box::new(ret),
                    required_params: 0,
                }
            }
            TypeExprKind::Tuple(elements) => {
                let types: Vec<_> = elements.iter().map(|e| self.resolve_type_expr(e)).collect();
                Type::Tuple(types)
            }
            TypeExprKind::Array(element_type) => {
                Type::Array(Box::new(self.resolve_type_expr(element_type)))
            }
            TypeExprKind::Result { ok_type, err_type } => {
                let ok = self.resolve_type_expr(ok_type);
                let err = self.resolve_type_expr(err_type);
                Type::Result {
                    ok_type: Box::new(ok),
                    err_type: Box::new(err),
                }
            }
            TypeExprKind::Path(segments) => {
                // Handle qualified type paths like module::Type
                if let Some(last) = segments.last() {
                    self.resolve_type_expr(&TypeExpr {
                        kind: TypeExprKind::Named(last.clone()),
                        span: type_expr.span.clone(),
                    })
                } else {
                    Type::Unknown
                }
            }
        }
    }

    /// Look up an impl method and convert it to a Function type.
    /// Returns None if the method doesn't exist.
    pub(super) fn impl_method_to_function(&self, type_name: &str, method: &str) -> Option<Type> {
        self.env
            .lookup_method(type_name, method)
            .map(|impl_method| {
                let param_types: Vec<Type> = impl_method
                    .params
                    .iter()
                    .map(|(_, ty)| ty.clone())
                    .collect();
                Type::Function {
                    params: param_types.clone(),
                    return_type: Box::new(impl_method.return_type.clone()),
                    required_params: impl_method.required_params,
                }
            })
    }

    pub(super) fn impl_method_to_function_with_bindings(
        &mut self,
        type_name: &str,
        method: &str,
        bindings: &HashMap<String, Type>,
    ) -> Option<Type> {
        let impl_method = self.env.lookup_method(type_name, method)?.clone();
        let params: Vec<Type> = impl_method
            .params
            .iter()
            .map(|(_, ty)| self.substitute_type(ty, bindings))
            .collect();
        let return_type = self.substitute_type(&impl_method.return_type, bindings);
        Some(Type::Function {
            required_params: impl_method.required_params,
            params,
            return_type: Box::new(return_type),
        })
    }

    fn suggest_variable(&self, name: &str) -> Option<String> {
        best_suggestion(
            name,
            self.env
                .visible_symbol_names()
                .chain(self.env.aggregate_type_names()),
        )
    }

    fn suggest_type_name(&self, name: &str) -> Option<String> {
        best_suggestion(
            name,
            PRIMITIVE_TYPE_NAMES
                .iter()
                .copied()
                .chain(self.env.type_names())
                .chain(self.env.trait_names())
                .chain(self.current_type_params.keys().map(String::as_str)),
        )
    }

    fn suggest_aggregate_type_name(&self, name: &str) -> Option<String> {
        best_suggestion(name, self.env.aggregate_type_names())
    }

    fn suggest_enum_name(&self, name: &str) -> Option<String> {
        best_suggestion(name, self.env.enum_names())
    }

    fn suggest_class_member(
        &self,
        class_name: &str,
        all_fields: &[(String, Type, bool)],
        all_methods: &[(String, Type, bool)],
        name: &str,
        is_call: bool,
    ) -> Option<String> {
        let impl_names = self
            .env
            .get_impl_methods(class_name)
            .into_iter()
            .flatten()
            .map(|m| m.name.as_str());
        if is_call {
            let callable_fields = all_fields.iter().filter_map(|(fname, fty, _)| {
                matches!(fty, Type::Function { .. }).then_some(fname.as_str())
            });
            best_suggestion(
                name,
                all_methods
                    .iter()
                    .map(|(m, _, _)| m.as_str())
                    .chain(impl_names)
                    .chain(callable_fields),
            )
        } else {
            best_suggestion(name, all_fields.iter().map(|(f, _, _)| f.as_str())).or_else(|| {
                best_suggestion(
                    name,
                    all_methods
                        .iter()
                        .map(|(m, _, _)| m.as_str())
                        .chain(impl_names),
                )
            })
        }
    }

    fn suggest_struct_member(
        &self,
        struct_name: &str,
        fields: &[(String, Type, bool)],
        methods: &[(String, Type, bool)],
        name: &str,
        is_call: bool,
    ) -> Option<String> {
        let impl_names = self
            .env
            .get_impl_methods(struct_name)
            .into_iter()
            .flatten()
            .map(|m| m.name.as_str());
        if is_call {
            let callable_fields = fields.iter().filter_map(|(fname, fty, _)| {
                matches!(fty, Type::Function { .. }).then_some(fname.as_str())
            });
            best_suggestion(
                name,
                methods
                    .iter()
                    .map(|(m, _, _)| m.as_str())
                    .chain(impl_names)
                    .chain(callable_fields),
            )
        } else {
            best_suggestion(name, fields.iter().map(|(f, _, _)| f.as_str())).or_else(|| {
                best_suggestion(
                    name,
                    methods.iter().map(|(m, _, _)| m.as_str()).chain(impl_names),
                )
            })
        }
    }

    fn suggest_interface_method(&self, interface_name: &str, name: &str) -> Option<String> {
        let type_def = self.env.lookup_type(interface_name)?;
        let TypeDefKind::Interface { methods } = &type_def.kind else {
            return None;
        };
        best_suggestion(name, methods.iter().map(|(m, _)| m.as_str()))
    }

    fn suggest_primitive_method(
        &self,
        type_name: &str,
        builtins: &[&str],
        name: &str,
    ) -> Option<String> {
        let impl_names = self
            .env
            .get_impl_methods(type_name)
            .into_iter()
            .flatten()
            .map(|m| m.name.as_str());
        best_suggestion(name, builtins.iter().copied().chain(impl_names))
    }

    fn check_field_access(
        &mut self,
        expr: &Expression,
        object: &Expression,
        field: &str,
        is_call: bool,
    ) -> Type {
        let obj_type = self.check_expression(object);
        self.validate_method_receiver_access(object, &obj_type, field, &expr.span);
        let resolved_type =
            self.resolve_field_access(&obj_type, object, field, &expr.span, is_call);
        // Record field resolution
        self.sema.field_resolution.insert(
            expr.id,
            crate::sema::FieldResolution {
                owner_type: obj_type,
                field_name: field.to_string(),
                is_method: matches!(&resolved_type, Type::Function { .. }),
                resolved_type: resolved_type.clone(),
            },
        );
        resolved_type
    }

    fn check_optional_access(
        &mut self,
        expr: &Expression,
        object: &Expression,
        field: &str,
        is_call: bool,
    ) -> Type {
        let obj_type = self.check_expression(object);

        match obj_type {
            Type::Null => Type::Null,
            Type::Any => Type::Optional(Box::new(Type::Any)),
            Type::Unknown => Type::Unknown,
            Type::Optional(inner) => {
                let field_type =
                    self.resolve_field_access(&inner, object, field, &expr.span, is_call);
                self.sema.field_resolution.insert(
                    expr.id,
                    crate::sema::FieldResolution {
                        owner_type: *inner,
                        field_name: field.to_string(),
                        is_method: matches!(&field_type, Type::Function { .. }),
                        resolved_type: field_type.clone(),
                    },
                );
                match field_type {
                    Type::Unknown => Type::Unknown,
                    Type::Optional(_) => field_type,
                    other => Type::Optional(Box::new(other)),
                }
            }
            Type::Struct(_) | Type::Class(_) => {
                let field_type =
                    self.resolve_field_access(&obj_type, object, field, &expr.span, is_call);
                self.sema.field_resolution.insert(
                    expr.id,
                    crate::sema::FieldResolution {
                        owner_type: obj_type,
                        field_name: field.to_string(),
                        is_method: matches!(&field_type, Type::Function { .. }),
                        resolved_type: field_type.clone(),
                    },
                );
                match field_type {
                    Type::Unknown => Type::Unknown,
                    Type::Optional(_) => field_type,
                    other => Type::Optional(Box::new(other)),
                }
            }
            other => {
                self.env.error(
                    &expr.span,
                    format!(
                        "Cannot use optional access '?.{}' on non-optional type '{}'",
                        field,
                        other.display_name()
                    ),
                );
                Type::Unknown
            }
        }
    }

    pub(super) fn resolve_generic_field_access(
        &mut self,
        instance: crate::sema::GenericTypeInstance,
        field: &str,
        span: &Span,
        is_call: bool,
    ) -> Type {
        let params = self
            .env
            .generic_type_params(&instance.base_name)
            .map(<[String]>::to_vec)
            .unwrap_or_default();
        let bindings: HashMap<String, Type> = params
            .into_iter()
            .zip(instance.args.iter().cloned())
            .collect();
        let Some(type_def) = self.env.lookup_type(&instance.base_name).cloned() else {
            let suggestion = self.suggest_type_name(&instance.base_name);
            self.env.record_error(CheckerError::UnknownType {
                name: instance.base_name,
                span: span.clone(),
                suggestion,
            });
            return Type::Unknown;
        };

        let suggestion = match &type_def.kind {
            TypeDefKind::Struct { fields, methods } => {
                for (field_name, field_type, _) in fields {
                    if field_name == field {
                        return self.substitute_type(field_type, &bindings);
                    }
                }
                for (method_name, method_type, _) in methods {
                    if method_name == field {
                        return self.substitute_type(method_type, &bindings);
                    }
                }
                if let Some(method_type) = self.impl_method_to_function_with_bindings(
                    &instance.base_name,
                    field,
                    &bindings,
                ) {
                    return method_type;
                }
                self.suggest_struct_member(&instance.base_name, fields, methods, field, is_call)
            }
            TypeDefKind::Class {
                fields, methods, ..
            } => {
                for (field_name, field_type, _) in fields {
                    if field_name == field {
                        return self.substitute_type(field_type, &bindings);
                    }
                }
                for (method_name, method_type, _) in methods {
                    if method_name == field {
                        return self.substitute_type(method_type, &bindings);
                    }
                }
                if let Some(method_type) = self.impl_method_to_function_with_bindings(
                    &instance.base_name,
                    field,
                    &bindings,
                ) {
                    return method_type;
                }
                self.suggest_class_member(&instance.base_name, fields, methods, field, is_call)
            }
            TypeDefKind::Enum { .. } if field == "__enum" || field == "__variant" => {
                return Type::String;
            }
            _ => None,
        };

        let base_msg = format!(
            "Unknown field or method: {} on type {}<{}>",
            field,
            instance.base_name,
            instance
                .args
                .iter()
                .map(Type::display_name)
                .collect::<Vec<_>>()
                .join(", ")
        );
        let msg = match suggestion {
            Some(name) => format!("{} (did you mean '{}'?)", base_msg, name),
            None => base_msg,
        };
        self.env.error(span, msg);
        Type::Unknown
    }

    /// Resolve field access on a type
    pub(super) fn resolve_field_access(
        &mut self,
        obj_type: &Type,
        object: &Expression,
        field: &str,
        span: &Span,
        is_call: bool,
    ) -> Type {
        if let Some(instance) = self.generic_type_instance(obj_type).cloned() {
            return self.resolve_generic_field_access(instance, field, span, is_call);
        }
        if obj_type.is_builtin_range() {
            return match field {
                "start" | "end" => Type::Int,
                "inclusive" => Type::Bool,
                _ => {
                    let suggestion = best_suggestion(field, ["start", "end", "inclusive"]);
                    self.env.record_error(CheckerError::UnknownField {
                        field: field.to_string(),
                        on_type: "range".to_string(),
                        span: span.clone(),
                        suggestion,
                    });
                    Type::Unknown
                }
            };
        }
        match obj_type {
            Type::Enum(_) => {
                if field == "__enum" || field == "__variant" {
                    Type::String
                } else {
                    self.env.error(
                        span,
                        format!(
                            "Enum values only have __enum and __variant fields, not '{}'",
                            field
                        ),
                    );
                    Type::Unknown
                }
            }
            Type::Class(name) => {
                let all_fields = self.env.get_class_fields(name);
                for (field_name, field_type, _) in &all_fields {
                    if field_name == field {
                        return field_type.clone();
                    }
                }
                let all_methods = self.env.get_class_methods(name);
                for (method_name, method_type, _) in &all_methods {
                    if method_name == field {
                        return method_type.clone();
                    }
                }
                if let Some(ty) = self.impl_method_to_function(name, field) {
                    return ty;
                }
                let suggestion =
                    self.suggest_class_member(name, &all_fields, &all_methods, field, is_call);
                if is_call {
                    self.env.record_error(CheckerError::UnknownMethod {
                        method: field.to_string(),
                        on_type: name.clone(),
                        span: span.clone(),
                        suggestion,
                    });
                } else {
                    self.env.record_error(CheckerError::UnknownField {
                        field: field.to_string(),
                        on_type: name.clone(),
                        span: span.clone(),
                        suggestion,
                    });
                }
                Type::Unknown
            }
            Type::Struct(name) => {
                let mut struct_suggestion = None;
                let mut known_struct = false;
                if let Some(type_def) = self.env.lookup_type(name) {
                    if let TypeDefKind::Struct { fields, methods } = &type_def.kind {
                        for (field_name, field_type, _) in fields {
                            if field_name == field {
                                return field_type.clone();
                            }
                        }
                        for (method_name, method_type, _) in methods {
                            if method_name == field {
                                return method_type.clone();
                            }
                        }
                        if let Some(ty) = self.impl_method_to_function(name, field) {
                            return ty;
                        }
                        known_struct = true;
                        struct_suggestion =
                            self.suggest_struct_member(name, fields, methods, field, is_call);
                    }
                }
                if known_struct {
                    if is_call {
                        self.env.record_error(CheckerError::UnknownMethod {
                            method: field.to_string(),
                            on_type: name.clone(),
                            span: span.clone(),
                            suggestion: struct_suggestion,
                        });
                    } else {
                        self.env.record_error(CheckerError::UnknownField {
                            field: field.to_string(),
                            on_type: name.clone(),
                            span: span.clone(),
                            suggestion: struct_suggestion,
                        });
                    }
                }
                Type::Unknown
            }
            Type::Interface(name) => {
                if let Some(ty) = self.instance_method_type(obj_type, field) {
                    return ty;
                }
                let suggestion = self.suggest_interface_method(name, field);
                self.env.record_error(CheckerError::UnknownMethod {
                    method: field.to_string(),
                    on_type: name.clone(),
                    span: span.clone(),
                    suggestion,
                });
                Type::Unknown
            }
            Type::Unknown => {
                if let ExpressionKind::Identifier(type_name) = &object.kind {
                    if let Some(impl_method) = self.env.lookup_method(type_name, field) {
                        if !impl_method.has_self {
                            return self.impl_method_to_function(type_name, field).unwrap();
                        }
                    }
                }
                Type::Unknown
            }
            Type::Any => Type::Any,
            Type::Int => {
                if let Some(ty) = self.impl_method_to_function("int", field) {
                    return ty;
                }
                let suggestion = self.suggest_primitive_method("int", &[], field);
                self.env.record_error(CheckerError::UnknownMethod {
                    method: field.to_string(),
                    on_type: "int".to_string(),
                    span: span.clone(),
                    suggestion,
                });
                Type::Unknown
            }
            Type::Float => {
                if let Some(ty) = self.impl_method_to_function("float", field) {
                    return ty;
                }
                let suggestion = self.suggest_primitive_method("float", &[], field);
                self.env.record_error(CheckerError::UnknownMethod {
                    method: field.to_string(),
                    on_type: "float".to_string(),
                    span: span.clone(),
                    suggestion,
                });
                Type::Unknown
            }
            Type::String => {
                if let Some(ty) = self.impl_method_to_function("string", field) {
                    return ty;
                }
                if field == "len" {
                    return Type::Function {
                        params: vec![],
                        return_type: Box::new(Type::Int),
                        required_params: 0,
                    };
                }
                let suggestion = self.suggest_primitive_method("string", &["len"], field);
                self.env.record_error(CheckerError::UnknownMethod {
                    method: field.to_string(),
                    on_type: "string".to_string(),
                    span: span.clone(),
                    suggestion,
                });
                Type::Unknown
            }
            Type::Array(inner) => {
                let specific_type_name = format!("[{}]", inner.display_name());
                if let Some(ty) = self.impl_method_to_function(&specific_type_name, field) {
                    return ty;
                }
                if let Some(ty) = self.impl_method_to_function("array", field) {
                    return ty;
                }
                match field {
                    "len" => Type::Function {
                        params: vec![],
                        return_type: Box::new(Type::Int),
                        required_params: 0,
                    },
                    "push" => Type::Function {
                        params: vec![*inner.clone()],
                        return_type: Box::new(Type::Void),
                        required_params: 1,
                    },
                    "pop" => Type::Function {
                        params: vec![],
                        return_type: Box::new(Type::Optional(inner.clone())),
                        required_params: 0,
                    },
                    _ => {
                        let specific_impls = self
                            .env
                            .get_impl_methods(&specific_type_name)
                            .into_iter()
                            .flatten()
                            .map(|m| m.name.as_str());
                        let generic_impls = self
                            .env
                            .get_impl_methods("array")
                            .into_iter()
                            .flatten()
                            .map(|m| m.name.as_str());
                        let suggestion = best_suggestion(
                            field,
                            ["len", "push", "pop"]
                                .into_iter()
                                .chain(specific_impls)
                                .chain(generic_impls),
                        );
                        self.env.record_error(CheckerError::UnknownMethod {
                            method: field.to_string(),
                            on_type: "array".to_string(),
                            span: span.clone(),
                            suggestion,
                        });
                        Type::Unknown
                    }
                }
            }
            _ => {
                self.env.record_error(CheckerError::CannotAccessField {
                    ty: obj_type.clone(),
                    span: span.clone(),
                });
                Type::Unknown
            }
        }
    }
}

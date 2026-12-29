//! Generic instantiation, type substitution, interface satisfaction, and channel/array refinement.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::{ImplMethod, Type, TypeChecker, TypeDefKind};
use crate::ast::*;
use crate::collections::{HashMap, HashSet};
use crate::errors::{CheckerError, TypeContext};
use crate::ids::{NodeId, SymbolId};

/// Represents a specific instantiation of a generic function.
///
/// UNUSED INFRA: Lira's generics use type erasure at runtime (see
/// `Type::TypeParam`), so codegen emits a single shared body per generic
/// function and never reads instantiation records. This type and the
/// `TypeChecker::generic_instantiations` set are retained only as scaffolding
/// for a *possible* future monomorphizing backend; nothing in the live
/// compilation pipeline consumes them. They are exercised solely by unit tests.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GenericInstantiation {
    /// The name of the generic function
    pub function_name: String,
    /// The concrete type names substituted for type parameters (in order)
    pub type_args: Vec<String>,
}

impl GenericInstantiation {
    /// Create a new instantiation from types
    pub fn new(function_name: String, types: &[Type]) -> Self {
        Self {
            function_name,
            type_args: types.iter().map(|t| t.display_name()).collect(),
        }
    }

    /// Generate a mangled name for this instantiation.
    ///
    /// UNUSED INFRA: would be the symbol name for a monomorphized specialization.
    /// Under the current type-erasure model no specializations are emitted, so
    /// this is only called from tests. Kept for a future monomorphizing backend.
    #[allow(dead_code)]
    pub fn mangled_name(&self) -> String {
        if self.type_args.is_empty() {
            self.function_name.clone()
        } else {
            let type_suffix: Vec<String> = self
                .type_args
                .iter()
                .map(|t| {
                    t.replace(" ", "_")
                        .replace("<", "_")
                        .replace(">", "_")
                        .replace(",", "_")
                })
                .collect();
            format!("{}${}", self.function_name, type_suffix.join("$"))
        }
    }
}

impl TypeChecker {
    /// Construct a source-facing nominal type for a concrete application of a
    /// user-defined generic aggregate and retain its recursive arguments in
    /// semantic metadata. The spelling is for diagnostics/hover only; no
    /// consumer may recover arguments by parsing it.
    pub(super) fn make_generic_type(&mut self, base_name: &str, args: Vec<Type>) -> Type {
        let display_name = format!(
            "{}<{}>",
            base_name,
            args.iter()
                .map(Type::display_name)
                .collect::<Vec<_>>()
                .join(", ")
        );
        self.sema.generic_type_instances.insert(
            display_name.clone(),
            crate::sema::GenericTypeInstance {
                base_name: base_name.to_string(),
                args,
            },
        );

        match self
            .env
            .lookup_type(base_name)
            .map(|definition| &definition.kind)
        {
            Some(TypeDefKind::Enum { .. }) => Type::Enum(display_name),
            Some(TypeDefKind::Interface { .. }) => Type::Interface(display_name),
            Some(TypeDefKind::Class { .. }) => Type::Class(display_name),
            _ => Type::Struct(display_name),
        }
    }

    pub(super) fn generic_type_instance(
        &self,
        ty: &Type,
    ) -> Option<&crate::sema::GenericTypeInstance> {
        let name = match ty {
            Type::Struct(name) | Type::Enum(name) | Type::Class(name) | Type::Interface(name) => {
                name
            }
            _ => return None,
        };
        self.sema.generic_type_instances.get(name)
    }

    /// Substitute already-resolved generic arguments without mutating semantic
    /// tables. Structural interface checks run through shared `&self` type
    /// compatibility paths, so they cannot use `substitute_type`, whose
    /// diagnostic-facing nominal construction records new instances.
    pub(super) fn substitute_type_readonly(
        &self,
        ty: &Type,
        bindings: &HashMap<String, Type>,
    ) -> Type {
        match ty {
            Type::TypeParam(name) => bindings.get(name).cloned().unwrap_or_else(|| ty.clone()),
            Type::Array(inner) => {
                Type::Array(Box::new(self.substitute_type_readonly(inner, bindings)))
            }
            Type::Channel(inner) => {
                Type::Channel(Box::new(self.substitute_type_readonly(inner, bindings)))
            }
            Type::Tuple(elements) => Type::Tuple(
                elements
                    .iter()
                    .map(|element| self.substitute_type_readonly(element, bindings))
                    .collect(),
            ),
            Type::Map(key, value) => Type::Map(
                Box::new(self.substitute_type_readonly(key, bindings)),
                Box::new(self.substitute_type_readonly(value, bindings)),
            ),
            Type::Optional(inner) => {
                Type::Optional(Box::new(self.substitute_type_readonly(inner, bindings)))
            }
            Type::Result { ok_type, err_type } => Type::Result {
                ok_type: Box::new(self.substitute_type_readonly(ok_type, bindings)),
                err_type: Box::new(self.substitute_type_readonly(err_type, bindings)),
            },
            Type::Function {
                params,
                return_type,
                required_params,
            } => Type::Function {
                params: params
                    .iter()
                    .map(|param| self.substitute_type_readonly(param, bindings))
                    .collect(),
                return_type: Box::new(self.substitute_type_readonly(return_type, bindings)),
                required_params: *required_params,
            },
            Type::Struct(name) | Type::Enum(name) | Type::Class(name) | Type::Interface(name) => {
                let Some(instance) = self.sema.generic_type_instances.get(name) else {
                    return ty.clone();
                };
                let args: Vec<Type> = instance
                    .args
                    .iter()
                    .map(|arg| self.substitute_type_readonly(arg, bindings))
                    .collect();
                let display_name = format!(
                    "{}<{}>",
                    instance.base_name,
                    args.iter()
                        .map(Type::display_name)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                match ty {
                    Type::Enum(_) => Type::Enum(display_name),
                    Type::Class(_) => Type::Class(display_name),
                    Type::Interface(_) => Type::Interface(display_name),
                    _ => Type::Struct(display_name),
                }
            }
            _ => ty.clone(),
        }
    }

    /// Substitute type parameters recursively, including parameters nested in
    /// a user-defined generic aggregate application.
    pub(super) fn substitute_type(&mut self, ty: &Type, bindings: &HashMap<String, Type>) -> Type {
        match ty {
            Type::TypeParam(name) => bindings.get(name).cloned().unwrap_or_else(|| ty.clone()),
            Type::Array(inner) => Type::Array(Box::new(self.substitute_type(inner, bindings))),
            Type::Channel(inner) => Type::Channel(Box::new(self.substitute_type(inner, bindings))),
            Type::Tuple(elements) => Type::Tuple(
                elements
                    .iter()
                    .map(|element| self.substitute_type(element, bindings))
                    .collect(),
            ),
            Type::Map(key, value) => Type::Map(
                Box::new(self.substitute_type(key, bindings)),
                Box::new(self.substitute_type(value, bindings)),
            ),
            Type::Optional(inner) => {
                Type::Optional(Box::new(self.substitute_type(inner, bindings)))
            }
            Type::Result { ok_type, err_type } => Type::Result {
                ok_type: Box::new(self.substitute_type(ok_type, bindings)),
                err_type: Box::new(self.substitute_type(err_type, bindings)),
            },
            Type::Function {
                params,
                return_type,
                required_params,
            } => Type::Function {
                params: params
                    .iter()
                    .map(|param| self.substitute_type(param, bindings))
                    .collect(),
                return_type: Box::new(self.substitute_type(return_type, bindings)),
                required_params: *required_params,
            },
            Type::Struct(_) | Type::Enum(_) | Type::Class(_) | Type::Interface(_)
                if self.generic_type_instance(ty).is_some() =>
            {
                let instance = self
                    .generic_type_instance(ty)
                    .expect("guarded generic type instance")
                    .clone();
                let args = instance
                    .args
                    .iter()
                    .map(|arg| self.substitute_type(arg, bindings))
                    .collect();
                self.make_generic_type(&instance.base_name, args)
            }
            _ => ty.clone(),
        }
    }

    /// Infer concrete bindings for every type parameter occurrence in a
    /// declared type. Repeated occurrences must agree exactly so a generic
    /// value cannot acquire conflicting native storage representations.
    pub(super) fn infer_type_bindings(
        &self,
        declared: &Type,
        actual: &Type,
        bindings: &mut HashMap<String, Type>,
    ) -> bool {
        if let Type::TypeParam(name) = declared {
            if matches!(actual, Type::Unknown | Type::TypeVar(_)) {
                return true;
            }
            return match bindings.get(name) {
                Some(bound) => bound == actual,
                None => {
                    bindings.insert(name.clone(), actual.clone());
                    true
                }
            };
        }

        match (declared, actual) {
            (Type::Array(declared), Type::Array(actual))
            | (Type::Channel(declared), Type::Channel(actual))
            | (Type::Optional(declared), Type::Optional(actual)) => {
                self.infer_type_bindings(declared, actual, bindings)
            }
            // A non-null value is assignable to an optional field without an
            // explicit wrapper. Preserve that relation during literal
            // inference so `Holder { value: Some(item) }` can infer the
            // `Holder<T>` argument from a declared `Maybe<T>?` field.
            (Type::Optional(declared), actual) if !matches!(actual, Type::Null) => {
                self.infer_type_bindings(declared, actual, bindings)
            }
            (Type::Tuple(declared), Type::Tuple(actual)) => {
                declared.len() == actual.len()
                    && declared.iter().zip(actual).all(|(declared, actual)| {
                        self.infer_type_bindings(declared, actual, bindings)
                    })
            }
            (Type::Map(declared_key, declared_value), Type::Map(actual_key, actual_value)) => {
                self.infer_type_bindings(declared_key, actual_key, bindings)
                    && self.infer_type_bindings(declared_value, actual_value, bindings)
            }
            (
                Type::Result {
                    ok_type: declared_ok,
                    err_type: declared_err,
                },
                Type::Result {
                    ok_type: actual_ok,
                    err_type: actual_err,
                },
            ) => {
                self.infer_type_bindings(declared_ok, actual_ok, bindings)
                    && self.infer_type_bindings(declared_err, actual_err, bindings)
            }
            (
                Type::Function {
                    params: declared_params,
                    return_type: declared_return,
                    ..
                },
                Type::Function {
                    params: actual_params,
                    return_type: actual_return,
                    ..
                },
            ) => {
                declared_params.len() == actual_params.len()
                    && declared_params
                        .iter()
                        .zip(actual_params)
                        .all(|(declared, actual)| {
                            self.infer_type_bindings(declared, actual, bindings)
                        })
                    && self.infer_type_bindings(declared_return, actual_return, bindings)
            }
            _ => match (
                self.generic_type_instance(declared),
                self.generic_type_instance(actual),
            ) {
                (Some(declared), Some(actual)) if declared.base_name == actual.base_name => {
                    declared.args.len() == actual.args.len()
                        && declared
                            .args
                            .iter()
                            .zip(&actual.args)
                            .all(|(declared, actual)| {
                                self.infer_type_bindings(declared, actual, bindings)
                            })
                }
                _ => true,
            },
        }
    }

    /// Return the resolved signature of an instance method.  The returned
    /// function retains its receiver in parameter zero, matching interface
    /// signatures.  Static methods are deliberately omitted: they cannot
    /// satisfy an instance-method requirement.
    pub(super) fn instance_method_type(&self, owner: &Type, method_name: &str) -> Option<Type> {
        match owner {
            Type::Class(name) => {
                let signature = self
                    .env
                    .get_class_methods(name)
                    .into_iter()
                    .find(|(candidate, _, _)| candidate == method_name)
                    .and_then(|(_, signature, _)| {
                        self.env
                            .declared_method_has_self(name, method_name)
                            .filter(|has_self| *has_self)
                            .map(|_| signature)
                    });
                signature.or_else(|| {
                    self.env
                        .lookup_method(name, method_name)
                        .and_then(|method| {
                            method.has_self.then(|| self.impl_method_signature(method))
                        })
                })
            }
            Type::Struct(name) => {
                let (owner_name, bindings) = self
                    .generic_type_instance(owner)
                    .map(|instance| {
                        let bindings = self
                            .env
                            .generic_type_params(&instance.base_name)
                            .unwrap_or(&[])
                            .iter()
                            .cloned()
                            .zip(instance.args.iter().cloned())
                            .collect();
                        (instance.base_name.as_str(), bindings)
                    })
                    .unwrap_or((name.as_str(), HashMap::new()));
                let signature = self.env.lookup_type(owner_name).and_then(|type_def| {
                    let TypeDefKind::Struct { methods, .. } = &type_def.kind else {
                        return None;
                    };
                    methods
                        .iter()
                        .find(|(candidate, _, _)| candidate == method_name)
                        .and_then(|(_, signature, _)| {
                            self.env
                                .declared_method_has_self(owner_name, method_name)
                                .filter(|has_self| *has_self)
                                .map(|_| self.substitute_type_readonly(signature, &bindings))
                        })
                });
                signature.or_else(|| {
                    self.env
                        .lookup_method(owner_name, method_name)
                        .and_then(|method| {
                            method.has_self.then(|| {
                                let signature = self.impl_method_signature(method);
                                self.substitute_type_readonly(&signature, &bindings)
                            })
                        })
                })
            }
            Type::Interface(name) => self.env.lookup_type(name).and_then(|type_def| {
                let TypeDefKind::Interface { methods } = &type_def.kind else {
                    return None;
                };
                methods
                    .iter()
                    .find(|(candidate, _)| candidate == method_name)
                    .map(|(_, signature)| signature.clone())
            }),
            Type::String => {
                if method_name == "len" {
                    Some(Type::Function {
                        params: vec![Type::String],
                        return_type: Box::new(Type::Int),
                        required_params: 1,
                    })
                } else {
                    self.env
                        .lookup_method("string", method_name)
                        .and_then(|method| {
                            method.has_self.then(|| self.impl_method_signature(method))
                        })
                }
            }
            Type::Array(inner) => {
                let specific_name = format!("[{}]", inner.display_name());
                self.env
                    .lookup_method(&specific_name, method_name)
                    .or_else(|| self.env.lookup_method("array", method_name))
                    .and_then(|method| method.has_self.then(|| self.impl_method_signature(method)))
                    .or_else(|| match method_name {
                        "len" => Some(Type::Function {
                            params: vec![Type::Array(inner.clone())],
                            return_type: Box::new(Type::Int),
                            required_params: 1,
                        }),
                        "push" => Some(Type::Function {
                            params: vec![Type::Array(inner.clone()), *inner.clone()],
                            return_type: Box::new(Type::Void),
                            required_params: 2,
                        }),
                        "pop" => Some(Type::Function {
                            params: vec![Type::Array(inner.clone())],
                            return_type: Box::new(Type::Optional(inner.clone())),
                            required_params: 1,
                        }),
                        _ => None,
                    })
            }
            Type::Int
            | Type::Float
            | Type::Bool
            | Type::Char
            | Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64 => self
                .env
                .lookup_method(&owner.display_name(), method_name)
                .and_then(|method| method.has_self.then(|| self.impl_method_signature(method))),
            _ => None,
        }
    }

    /// Return the declaration's default mask using the same lookup precedence
    /// as `instance_method_type`. A missing entry is treated conservatively by
    /// interface checking rather than guessed from an aggregate count.
    pub(super) fn instance_method_default_mask(
        &self,
        owner: &Type,
        method_name: &str,
    ) -> Option<Vec<bool>> {
        match owner {
            Type::Class(name) => {
                let declared = self
                    .env
                    .get_class_methods(name)
                    .into_iter()
                    .any(|(candidate, _, _)| candidate == method_name)
                    && self
                        .env
                        .declared_method_has_self(name, method_name)
                        .unwrap_or(false);
                if declared {
                    self.env.declared_method_defaults(name, method_name)
                } else {
                    self.env
                        .lookup_method(name, method_name)
                        .and_then(|method| method.has_self.then(|| method.default_params.clone()))
                }
            }
            Type::Struct(name) => {
                let owner_name = self
                    .generic_type_instance(owner)
                    .map(|instance| instance.base_name.as_str())
                    .unwrap_or(name.as_str());
                let declared = self
                    .env
                    .lookup_type(owner_name)
                    .and_then(|type_def| {
                        let TypeDefKind::Struct { methods, .. } = &type_def.kind else {
                            return None;
                        };
                        Some(
                            methods
                                .iter()
                                .any(|(candidate, _, _)| candidate == method_name),
                        )
                    })
                    .unwrap_or(false)
                    && self
                        .env
                        .declared_method_has_self(owner_name, method_name)
                        .unwrap_or(false);
                if declared {
                    self.env.declared_method_defaults(owner_name, method_name)
                } else {
                    self.env
                        .lookup_method(owner_name, method_name)
                        .and_then(|method| method.has_self.then(|| method.default_params.clone()))
                }
            }
            Type::Interface(name) => self.env.declared_method_defaults(name, method_name),
            Type::String if method_name == "len" => Some(vec![false]),
            Type::String => self
                .env
                .lookup_method("string", method_name)
                .and_then(|method| method.has_self.then(|| method.default_params.clone())),
            Type::Array(inner) => {
                let specific_name = format!("[{}]", inner.display_name());
                self.env
                    .lookup_method(&specific_name, method_name)
                    .or_else(|| self.env.lookup_method("array", method_name))
                    .and_then(|method| method.has_self.then(|| method.default_params.clone()))
                    .or_else(|| match method_name {
                        "len" | "pop" => Some(vec![false]),
                        "push" => Some(vec![false, false]),
                        _ => None,
                    })
            }
            Type::Int
            | Type::Float
            | Type::Bool
            | Type::Char
            | Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64 => self
                .env
                .lookup_method(&owner.display_name(), method_name)
                .and_then(|method| method.has_self.then(|| method.default_params.clone())),
            _ => None,
        }
    }

    pub(super) fn impl_method_signature(&self, method: &ImplMethod) -> Type {
        let params: Vec<Type> = method.params.iter().map(|(_, ty)| ty.clone()).collect();
        Type::Function {
            required_params: method.required_params,
            params,
            return_type: Box::new(method.return_type.clone()),
        }
    }

    pub(super) fn interface_methods(&self, interface_name: &str) -> Option<Vec<(String, Type)>> {
        self.env.lookup_type(interface_name).and_then(|type_def| {
            let TypeDefKind::Interface { methods } = &type_def.kind else {
                return None;
            };
            Some(methods.clone())
        })
    }

    /// Compare callable signatures after removing their receiver slots.
    /// Parameters are contravariant and results covariant, using the same
    /// environment-aware relation as ordinary calls and assignments.
    pub(super) fn instance_callable_compatible(
        &self,
        actual: &Type,
        actual_defaults: &[bool],
        expected: &Type,
        expected_defaults: &[bool],
    ) -> bool {
        self.instance_callable_compatible_with_seen(
            actual,
            actual_defaults,
            expected,
            expected_defaults,
            &mut HashSet::new(),
        )
    }

    pub(super) fn instance_callable_compatible_with_seen(
        &self,
        actual: &Type,
        actual_defaults: &[bool],
        expected: &Type,
        expected_defaults: &[bool],
        seen: &mut HashSet<(String, String)>,
    ) -> bool {
        let (
            Type::Function {
                params: actual_params,
                return_type: actual_return,
                required_params: actual_required,
            },
            Type::Function {
                params: expected_params,
                return_type: expected_return,
                required_params: expected_required,
            },
        ) = (actual, expected)
        else {
            return false;
        };
        let actual_params = actual_params.get(1..).unwrap_or(&[]);
        let expected_params = expected_params.get(1..).unwrap_or(&[]);
        let actual_defaults = actual_defaults.get(1..).unwrap_or(&[]);
        let expected_defaults = expected_defaults.get(1..).unwrap_or(&[]);
        actual_params.len() == expected_params.len()
            && actual_required <= expected_required
            && actual_defaults.len() == actual_params.len()
            && expected_defaults.len() == expected_params.len()
            && actual_defaults
                .iter()
                .zip(expected_defaults)
                .all(|(actual, expected)| !expected || *actual)
            && actual_params
                .iter()
                .zip(expected_params)
                .all(|(actual, expected)| self.types_compatible_with_seen(expected, actual, seen))
            // A value-returning implementation can satisfy a void interface
            // method because the caller discards the result. The reverse is
            // impossible: `Any` must not turn an absent result into a value.
            && (!matches!(actual_return.as_ref(), Type::Void)
                || matches!(expected_return.as_ref(), Type::Void))
            && self.types_compatible_with_seen(actual_return, expected_return, seen)
    }

    pub(super) fn type_satisfies_interface(
        &self,
        actual: &Type,
        interface_name: &str,
        seen: &mut HashSet<(String, String)>,
    ) -> bool {
        let key = (actual.display_name(), interface_name.to_string());
        if !seen.insert(key) {
            return true;
        }
        let Some(requirements) = self.interface_methods(interface_name) else {
            return false;
        };
        requirements.iter().all(|(method_name, required)| {
            let Some(implemented) = self.instance_method_type(actual, method_name) else {
                return false;
            };
            let Some(actual_defaults) = self.instance_method_default_mask(actual, method_name)
            else {
                return false;
            };
            let Some(expected_defaults) = self
                .env
                .declared_method_defaults(interface_name, method_name)
            else {
                return false;
            };
            self.instance_callable_compatible_with_seen(
                &implemented,
                &actual_defaults,
                required,
                &expected_defaults,
                seen,
            )
        })
    }

    pub(super) fn type_satisfies_interface_direct(
        &self,
        actual: &Type,
        interface_name: &str,
    ) -> bool {
        self.type_satisfies_interface(actual, interface_name, &mut HashSet::new())
    }

    /// Snapshot the finite set of concrete types that this checked program can
    /// erase or convert at runtime. Backends use the result to emit witnesses
    /// and bounded dynamic interface checks; checker compatibility remains the
    /// single authority for membership.
    pub(super) fn collect_runtime_interface_implementations(&self) -> HashMap<String, Vec<Type>> {
        fn push_unique(candidates: &mut Vec<Type>, ty: &Type) {
            if matches!(
                ty,
                Type::Any
                    | Type::Unknown
                    | Type::TypeVar(_)
                    | Type::TypeParam(_)
                    | Type::Void
                    | Type::Null
            ) || candidates.iter().any(|candidate| candidate == ty)
            {
                return;
            }
            candidates.push(ty.clone());
        }

        let mut candidates = vec![
            Type::Int,
            Type::Float,
            Type::Bool,
            Type::String,
            Type::Char,
            Type::Int8,
            Type::Int16,
            Type::Int32,
            Type::Int64,
            Type::UInt8,
            Type::UInt16,
            Type::UInt32,
            Type::UInt64,
        ];
        for ty in self
            .sema
            .expr_types
            .values()
            .chain(self.sema.pattern_types.values())
            .chain(self.sema.stmt_types.values())
            .chain(self.sema.symbols.values().map(|symbol| &symbol.ty))
        {
            push_unique(&mut candidates, ty);
        }
        for (name, definition) in &self.env.type_defs {
            let has_unresolved_owner_params = self
                .env
                .generic_type_params(name)
                .is_some_and(|params| !params.is_empty());
            if has_unresolved_owner_params {
                continue;
            }
            let ty = match &definition.kind {
                TypeDefKind::Class { .. } => Some(Type::Class(name.clone())),
                TypeDefKind::Struct { .. } => Some(Type::Struct(name.clone())),
                TypeDefKind::Enum { .. } => Some(Type::Enum(name.clone())),
                TypeDefKind::Interface { .. } => Some(Type::Interface(name.clone())),
                TypeDefKind::Alias(target) => Some(target.clone()),
            };
            if let Some(ty) = ty {
                push_unique(&mut candidates, &ty);
            }
        }
        for (display_name, instance) in &self.sema.generic_type_instances {
            let ty = match self
                .env
                .lookup_type(&instance.base_name)
                .map(|def| &def.kind)
            {
                Some(TypeDefKind::Class { .. }) => Type::Class(display_name.clone()),
                Some(TypeDefKind::Enum { .. }) => Type::Enum(display_name.clone()),
                Some(TypeDefKind::Interface { .. }) => Type::Interface(display_name.clone()),
                _ => Type::Struct(display_name.clone()),
            };
            push_unique(&mut candidates, &ty);
        }
        candidates.sort_by_key(Type::display_name);

        let mut implementations = HashMap::new();
        let mut interfaces: Vec<String> = self
            .env
            .type_defs
            .iter()
            .filter(|(_, definition)| matches!(definition.kind, TypeDefKind::Interface { .. }))
            .map(|(name, _)| name.clone())
            .collect();
        interfaces.sort();
        for interface in interfaces {
            let conformers: Vec<Type> = candidates
                .iter()
                .filter(|candidate| self.type_satisfies_interface_direct(candidate, &interface))
                .cloned()
                .collect();
            implementations.insert(interface, conformers);
        }
        implementations
    }

    pub(super) fn interface_compatibility_message(
        &self,
        actual: &Type,
        expected: &Type,
    ) -> Option<String> {
        let Type::Interface(interface_name) = expected else {
            return None;
        };
        let requirements = self.interface_methods(interface_name)?;
        for (method_name, required) in requirements {
            let Some(implemented) = self.instance_method_type(actual, &method_name) else {
                return Some(format!(
                    "Type '{}' does not satisfy interface '{}': missing instance method '{}'",
                    actual.display_name(),
                    interface_name,
                    method_name
                ));
            };
            let actual_defaults = self.instance_method_default_mask(actual, &method_name);
            let expected_defaults = self
                .env
                .declared_method_defaults(interface_name, &method_name);
            if actual_defaults
                .as_deref()
                .zip(expected_defaults.as_deref())
                .is_none_or(|(actual_defaults, expected_defaults)| {
                    !self.instance_callable_compatible(
                        &implemented,
                        actual_defaults,
                        &required,
                        expected_defaults,
                    )
                })
            {
                return Some(format!(
                    "Type '{}' does not satisfy interface '{}': method '{}' has an incompatible signature",
                    actual.display_name(), interface_name, method_name
                ));
            }
        }
        None
    }

    pub(super) fn record_interface_compatibility_error(
        &mut self,
        actual: &Type,
        expected: &Type,
        span: &Span,
    ) {
        if let Some(message) = self.interface_compatibility_message(actual, expected) {
            self.env.error(span, message);
        }
    }

    /// Check compatibility with access to the declaration environment.
    ///
    /// `Type::is_compatible_with` remains useful for standalone type values,
    /// but nominal class subtyping requires the parent graph. Keep the
    /// structural relation here so nested arrays, channels, optionals,
    /// results, and function signatures all carry class upcasts consistently.
    pub(super) fn types_compatible(&self, actual: &Type, expected: &Type) -> bool {
        self.types_compatible_with_seen(actual, expected, &mut HashSet::new())
    }

    pub(super) fn types_compatible_with_seen(
        &self,
        actual: &Type,
        expected: &Type,
        seen: &mut HashSet<(String, String)>,
    ) -> bool {
        match (actual, expected) {
            (actual, expected) if actual == expected => true,
            (Type::Any, _) | (_, Type::Any) => true,
            (Type::Unknown, _) | (_, Type::Unknown) => true,
            (Type::TypeParam(a), Type::TypeParam(b)) => a == b,
            // Arrays and channels are mutable containers.  Treat their
            // element types invariantly at assignment/call boundaries so a
            // `[Dog]` or `Channel<Dog>` cannot be aliased as an
            // `[Animal]`/`Channel<Animal>` and then receive an unrelated
            // sibling value.  A fresh array literal gets the narrower,
            // one-way check in `expression_compatible` below.
            (Type::Array(actual), Type::Array(expected))
            | (Type::Channel(actual), Type::Channel(expected)) => {
                actual == expected && !actual.contains_unresolved_storage_type()
            }
            // Tuples are immutable value aggregates, so their positions may
            // use the normal (including nominal class) compatibility rule.
            (Type::Tuple(actual), Type::Tuple(expected)) => {
                actual.len() == expected.len()
                    && actual.iter().zip(expected).all(|(actual, expected)| {
                        self.types_compatible_with_seen(actual, expected, seen)
                    })
            }
            // Maps are mutable key/value stores and therefore invariant in
            // both dimensions, just like arrays and channels.
            (Type::Map(actual_key, actual_value), Type::Map(expected_key, expected_value)) => {
                actual_key == expected_key
                    && actual_value == expected_value
                    && !actual_key.contains_unresolved_storage_type()
                    && !actual_value.contains_unresolved_storage_type()
            }
            (Type::Null, Type::Optional(_)) => true,
            (Type::Optional(actual), Type::Optional(expected)) => {
                self.types_compatible_with_seen(actual, expected, seen)
            }
            (actual, Type::Optional(expected)) => {
                self.types_compatible_with_seen(actual, expected, seen)
            }
            (
                Type::Result {
                    ok_type: actual_ok,
                    err_type: actual_err,
                },
                Type::Result {
                    ok_type: expected_ok,
                    err_type: expected_err,
                },
            ) => {
                self.types_compatible_with_seen(actual_ok, expected_ok, seen)
                    && self.types_compatible_with_seen(actual_err, expected_err, seen)
            }
            (Type::Class(actual), Type::Class(expected)) => {
                self.env.is_class_subtype(actual, expected)
            }
            (_, Type::Interface(expected)) => self.type_satisfies_interface(actual, expected, seen),
            (
                Type::Function {
                    params: actual_params,
                    return_type: actual_return,
                    ..
                },
                Type::Function {
                    params: expected_params,
                    return_type: expected_return,
                    ..
                },
            ) => {
                actual_params.len() == expected_params.len()
                    && actual_params
                        .iter()
                        .zip(expected_params)
                        .all(|(actual, expected)| {
                            self.types_compatible_with_seen(expected, actual, seen)
                        })
                    && self.types_compatible_with_seen(actual_return, expected_return, seen)
            }
            _ => actual.is_compatible_with(expected),
        }
    }

    /// Equality is symmetric even though assignment compatibility is not.
    /// Dynamic/unknown operands remain available for recovery and `any`
    /// dispatch, numeric families compare through the language coercion, and
    /// nominal/optional values must be compatible in at least one direction.
    pub(super) fn equality_compatible(&self, left: &Type, right: &Type) -> bool {
        if matches!(left, Type::Any | Type::Unknown) || matches!(right, Type::Any | Type::Unknown) {
            return true;
        }
        if left.is_numeric() && right.is_numeric() {
            return true;
        }
        if left == right {
            return true;
        }
        match (left, right) {
            (Type::Null, Type::Optional(_)) | (Type::Optional(_), Type::Null) => true,
            _ => self.types_compatible(left, right) || self.types_compatible(right, left),
        }
    }

    /// Whether an explicit `as` cast has defined type-level semantics.
    ///
    /// Pointer-backed values deliberately require exact storage types (apart
    /// from nominal class upcasts). Sharing a runtime pointer representation is
    /// not enough: reinterpreting `[int]` as `[string]`, for example, corrupts
    /// the native backend's typed element slots.
    pub(super) fn cast_compatible(&self, source: &Type, target: &Type) -> bool {
        if source == target {
            return true;
        }
        if matches!(
            source,
            Type::Unknown | Type::Any | Type::TypeVar(_) | Type::TypeParam(_)
        ) || matches!(
            target,
            Type::Unknown | Type::Any | Type::TypeVar(_) | Type::TypeParam(_)
        ) {
            return true;
        }
        if matches!(target, Type::String) && !matches!(source, Type::Void) {
            return true;
        }
        if source.is_numeric() && target.is_numeric() {
            return true;
        }
        if matches!(source, Type::Char) && target.is_integer() {
            return true;
        }
        if matches!(source, Type::Bool) && target.is_numeric() {
            return true;
        }
        if matches!(source, Type::String) && target.is_integer() {
            return true;
        }
        if let (Type::Class(child), Type::Class(parent)) = (source, target) {
            return self.env.is_class_subtype(child, parent);
        }
        if let Type::Interface(target_interface) = target {
            return self.type_satisfies_interface_direct(source, target_interface);
        }
        if let Type::Optional(target_inner) = target {
            if matches!(source, Type::Null) || source == target_inner.as_ref() {
                return true;
            }
            if let (Type::Class(child), Type::Class(parent)) = (source, target_inner.as_ref()) {
                return self.env.is_class_subtype(child, parent);
            }
            if let Type::Interface(target_interface) = target_inner.as_ref() {
                return self.type_satisfies_interface_direct(source, target_interface);
            }
        }
        false
    }

    /// Return compatibility for an overriding method's result. This is
    /// deliberately narrower than ordinary expression compatibility: an
    /// override may preserve the exact result type or narrow a nominal class
    /// result, but dynamic/unknown and numeric coercions must not weaken the
    /// parent's contract.
    pub(super) fn override_return_compatible(&self, actual: &Type, expected: &Type) -> bool {
        if actual == expected {
            return true;
        }
        match (actual, expected) {
            (Type::Class(actual), Type::Class(expected)) => {
                self.env.is_class_subtype(actual, expected)
            }
            (Type::Optional(actual), Type::Optional(expected)) => {
                self.override_return_compatible(actual, expected)
            }
            (Type::Tuple(actual), Type::Tuple(expected)) => {
                actual.len() == expected.len()
                    && actual
                        .iter()
                        .zip(expected)
                        .all(|(actual, expected)| self.override_return_compatible(actual, expected))
            }
            _ => false,
        }
    }

    /// Check an expression against an expected type, retaining the useful
    /// covariance of a freshly-created array literal without making mutable
    /// array values covariant.  For example, `[Dog {}]` can initialize an
    /// explicitly typed `[Animal]`, while a previously-bound `[Dog]` cannot.
    pub(super) fn expression_compatible(
        &self,
        expression: &Expression,
        actual: &Type,
        expected: &Type,
    ) -> bool {
        if self.types_compatible(actual, expected) {
            return true;
        }

        match (&expression.kind, expected) {
            (
                ExpressionKind::EnumVariant {
                    enum_name,
                    variant_name,
                },
                Type::Enum(expected_name),
            ) if matches!(actual, Type::Enum(actual_name) if actual_name == enum_name)
                && self
                    .sema
                    .generic_type_instances
                    .get(expected_name)
                    .is_some_and(|instance| instance.base_name == *enum_name)
                && self.env.lookup_type(enum_name).is_some_and(|definition| {
                    matches!(&definition.kind, TypeDefKind::Enum { variants }
                        if variants.iter().any(|(name, fields)| name == variant_name && fields.is_empty()))
                }) =>
            {
                // A unit variant contains no generic payload slots, so it can
                // safely adopt the expected concrete enum application.
                true
            }
            (ExpressionKind::Call { callee, .. }, Type::Channel(_))
                if matches!(actual, Type::Channel(element) if element.contains_unresolved_storage_type())
                    && matches!(&callee.kind, ExpressionKind::Identifier(name) if name == "chan") =>
            {
                true
            }
            (ExpressionKind::Array(elements), Type::Array(expected_element)) => {
                elements.iter().all(|element| {
                    let Some(element_type) = self.sema.expr_types.get(&element.id) else {
                        return false;
                    };
                    self.fresh_storage_value_compatible(element, element_type, expected_element)
                })
            }
            (ExpressionKind::Map(entries), Type::Map(expected_key, expected_value)) => {
                entries.iter().all(|(key, value)| {
                    let (Some(key_type), Some(value_type)) = (
                        self.sema.expr_types.get(&key.id),
                        self.sema.expr_types.get(&value.id),
                    ) else {
                        return false;
                    };
                    self.fresh_storage_value_compatible(key, key_type, expected_key)
                        && self.fresh_storage_value_compatible(value, value_type, expected_value)
                })
            }
            (ExpressionKind::Tuple(elements), Type::Tuple(expected_elements)) => {
                elements.len() == expected_elements.len()
                    && elements
                        .iter()
                        .zip(expected_elements)
                        .all(|(element, expected_element)| {
                            let Some(element_type) = self.sema.expr_types.get(&element.id) else {
                                return false;
                            };
                            self.expression_compatible(element, element_type, expected_element)
                        })
            }
            (
                ExpressionKind::Array(_) | ExpressionKind::Map(_) | ExpressionKind::Tuple(_),
                Type::Optional(inner),
            ) => self.expression_compatible(expression, actual, inner),
            _ => false,
        }
    }

    pub(super) fn storage_value_compatible(&self, actual: &Type, expected: &Type) -> bool {
        if matches!(actual, Type::Any | Type::Unknown | Type::TypeVar(_)) && actual != expected {
            return false;
        }
        self.types_compatible(actual, expected)
    }

    pub(super) fn fresh_storage_value_compatible(
        &self,
        expression: &Expression,
        actual: &Type,
        expected: &Type,
    ) -> bool {
        if matches!(
            &expression.kind,
            ExpressionKind::Array(_) | ExpressionKind::Map(_) | ExpressionKind::Tuple(_)
        ) {
            self.expression_compatible(expression, actual, expected)
        } else {
            self.storage_value_compatible(actual, expected)
        }
    }

    pub(super) fn is_fresh_unresolved_storage(expression: &Expression, ty: &Type) -> bool {
        match (&expression.kind, ty) {
            (ExpressionKind::Array(_), Type::Array(_))
            | (ExpressionKind::Map(_), Type::Map(_, _)) => true,
            (ExpressionKind::Call { callee, .. }, Type::Channel(element))
                if element.contains_unresolved_storage_type() =>
            {
                matches!(&callee.kind, ExpressionKind::Identifier(name) if name == "chan")
            }
            (ExpressionKind::Tuple(expressions), Type::Tuple(types)) => {
                expressions.len() == types.len()
                    && expressions.iter().zip(types).all(|(expression, ty)| {
                        !ty.contains_unresolved_storage_type()
                            || Self::is_fresh_unresolved_storage(expression, ty)
                    })
            }
            _ => false,
        }
    }

    /// Find the nearest common superclass for a non-empty list of class
    /// values. Walking the first value's ancestry is sufficient for Lira's
    /// single-inheritance model, and the visited set keeps malformed source
    /// from turning inference into an unbounded loop.
    pub(super) fn common_class_type(&self, types: &[Type]) -> Option<Type> {
        let Type::Class(first) = types.first()? else {
            return None;
        };
        if !types.iter().all(|ty| matches!(ty, Type::Class(_))) {
            return None;
        }

        let mut candidate = first.clone();
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(candidate.clone()) {
                return None;
            }
            if types.iter().all(
                |ty| matches!(ty, Type::Class(name) if self.env.is_class_subtype(name, &candidate)),
            ) {
                return Some(Type::Class(candidate));
            }
            candidate = self.env.get_parent_class(&candidate)?;
        }
    }

    pub(super) fn validate_method_receiver_access(
        &mut self,
        object: &Expression,
        object_type: &Type,
        method_name: &str,
        span: &Span,
    ) {
        let Type::Class(type_name) = object_type else {
            return;
        };
        let is_type_name = matches!(&object.kind, ExpressionKind::Identifier(name)
            if self.env.lookup(name).is_none() && self.env.lookup_type(name).is_some());
        let Some(has_self) = self.env.declared_method_has_self(type_name, method_name) else {
            return;
        };

        if is_type_name && has_self {
            self.env.error(
                span,
                format!(
                    "Cannot access instance method '{}' through type '{}'",
                    method_name, type_name
                ),
            );
        } else if !is_type_name && !has_self {
            self.env.error(
                span,
                format!(
                    "Cannot access static method '{}' through an instance of '{}'",
                    method_name, type_name
                ),
            );
        }
    }

    /// Record a declaration in the semantic tables: insert the symbol entry and
    /// link the declaration node to the binding so a cursor *on the declaration*
    /// resolves to the same id as its uses.
    pub(super) fn record_decl(
        &mut self,
        id: SymbolId,
        name: &str,
        ty: Type,
        kind: crate::sema::SymbolKind,
        decl_node: NodeId,
    ) {
        self.sema.symbols.insert(
            id,
            crate::sema::SymbolEntry {
                id,
                name: name.to_string(),
                ty,
                kind,
                decl_node,
            },
        );
        self.sema.symbol_refs.insert(decl_node, id);
    }

    pub(super) fn unresolved_channel_alias_source(
        &self,
        initializer: &Expression,
        inferred_type: &Type,
    ) -> Option<SymbolId> {
        if !matches!(&initializer.kind, ExpressionKind::Identifier(_))
            || !matches!(
                inferred_type,
                Type::Channel(element)
                    if matches!(element.as_ref(), Type::Unknown | Type::TypeVar(_))
            )
        {
            return None;
        }
        self.sema.symbol_refs.get(&initializer.id).copied()
    }

    pub(super) fn channel_alias_root(&self, id: SymbolId) -> SymbolId {
        let mut root = id;
        while let Some(next) = self.channel_alias_roots.get(&root).copied() {
            if next == root {
                break;
            }
            root = next;
        }
        root
    }

    pub(super) fn register_unresolved_channel_alias(&mut self, alias: SymbolId, source: SymbolId) {
        self.channel_alias_roots
            .insert(alias, self.channel_alias_root(source));
    }

    pub(super) fn is_unresolved_channel_rebinding(
        &self,
        target: &Type,
        value: &Type,
        value_expr: &Expression,
    ) -> bool {
        let unresolved_channels = matches!(
            (target, value),
            (Type::Channel(target), Type::Channel(value))
                if matches!(target.as_ref(), Type::Unknown | Type::TypeVar(_))
                    && matches!(value.as_ref(), Type::Unknown | Type::TypeVar(_))
        );
        unresolved_channels
            && match &value_expr.kind {
                ExpressionKind::Identifier(_) => true,
                ExpressionKind::Call { callee, .. } => {
                    matches!(&callee.kind, ExpressionKind::Identifier(name) if name == "chan")
                }
                _ => false,
            }
    }

    pub(super) fn detach_channel_alias(&mut self, target: SymbolId) {
        let root = self.channel_alias_root(target);
        let remaining: Vec<_> = self
            .sema
            .symbols
            .keys()
            .copied()
            .filter(|id| *id != target && self.channel_alias_root(*id) == root)
            .collect();

        if target == root {
            if let Some(new_root) = remaining.first().copied() {
                for alias in remaining {
                    if alias == new_root {
                        self.channel_alias_roots.remove(&alias);
                    } else {
                        self.channel_alias_roots.insert(alias, new_root);
                    }
                }
            }
        }
        self.channel_alias_roots.remove(&target);
    }

    /// An assignment changes one binding's endpoint, unlike an initializer
    /// alias. Detach it from its old inference group for a fresh `chan()`, or
    /// attach it to the group named on the right hand side.
    pub(super) fn rebind_unresolved_channel_alias(
        &mut self,
        target: &Expression,
        value: &Expression,
    ) {
        let Some(target_id) = self.sema.symbol_refs.get(&target.id).copied() else {
            return;
        };

        self.detach_channel_alias(target_id);
        match &value.kind {
            ExpressionKind::Call { callee, .. } if matches!(&callee.kind, ExpressionKind::Identifier(name) if name == "chan") =>
                {}
            ExpressionKind::Identifier(_) => {
                if let Some(source_id) = self.sema.symbol_refs.get(&value.id).copied() {
                    self.register_unresolved_channel_alias(target_id, source_id);
                }
            }
            _ => {}
        }
    }

    /// Refine every live alias of an unresolved `chan()` result.  The semantic
    /// table keeps historical declarations for tooling, while `TypeEnv` only
    /// contains the scopes currently in reach; updating both is intentional.
    pub(super) fn refine_unknown_channel_alias_group(
        &mut self,
        receiver: SymbolId,
        element: Type,
    ) -> bool {
        if !self.env.refine_unknown_channel(receiver, element.clone()) {
            return false;
        }

        let root = self.channel_alias_root(receiver);
        let aliases: Vec<_> = self
            .sema
            .symbols
            .keys()
            .copied()
            .filter(|id| self.channel_alias_root(*id) == root)
            .collect();
        let refined = Type::Channel(Box::new(element.clone()));

        for alias in aliases {
            if alias != receiver {
                // An alias may belong to a scope that has already ended. Its
                // semantic entry is still useful to the LSP, but no longer has
                // a live environment binding to update.
                let _ = self.env.refine_unknown_channel(alias, element.clone());
            }
            if let Some(symbol) = self.sema.symbols.get_mut(&alias) {
                symbol.ty = refined.clone();
            }
        }

        true
    }

    /// Apply the element type learned by `push(xs, value)` or
    /// `xs.push(value)` to a binding introduced by `let xs = []`.
    pub(super) fn refine_array_from_push(&mut self, receiver: &Expression, value: &Expression) {
        let Some(symbol_id) = self.sema.symbol_refs.get(&receiver.id).copied() else {
            return;
        };
        let Some(element_ty) = self.sema.expr_types.get(&value.id).cloned() else {
            return;
        };
        if matches!(element_ty, Type::Unknown | Type::TypeVar(_)) {
            return;
        }
        if let Some(symbol) = self.sema.symbols.get(&symbol_id) {
            if let Type::Array(inner) = &symbol.ty {
                // A mutable array keeps its declared element type, but a
                // value of a subtype is safe to insert into that storage.
                // Do not require the reverse conversion here: `[Animal]` is
                // intentionally able to receive a `Dog`, while the array
                // value itself remains invariant at assignment boundaries.
                if !matches!(inner.as_ref(), Type::Unknown | Type::TypeVar(_) | Type::Any)
                    && !self.storage_value_compatible(&element_ty, inner)
                {
                    self.env.record_error(CheckerError::TypeMismatchContext {
                        context: TypeContext::ArrayElement,
                        expected: inner.as_ref().clone(),
                        got: element_ty,
                        span: value.span.clone(),
                    });
                    return;
                }
            }
        }
        let Some(symbol) = self.sema.symbols.get(&symbol_id) else {
            return;
        };
        let Type::Array(inner) = &symbol.ty else {
            return;
        };
        // Concrete arrays preserve their declared/inferred element type after
        // a safe push. Only an untyped/unknown array is refined by its first
        // element.
        let refined = if matches!(inner.as_ref(), Type::Unknown | Type::TypeVar(_)) {
            let Some(refined) = self.env.refine_array_for_push(symbol_id, element_ty) else {
                return;
            };
            refined
        } else {
            symbol.ty.clone()
        };
        if let Some(symbol) = self.sema.symbols.get_mut(&symbol_id) {
            symbol.ty = refined.clone();
        }
        self.sema.expr_types.insert(receiver.id, refined);
    }

    /// Refine a directly-bound `chan()` result from its first send and enforce
    /// the channel element type that subsequent sends must accept.
    pub(super) fn check_send_channel_types(&mut self, receiver: &Expression, value: &Expression) {
        let Some(channel_ty) = self.sema.expr_types.get(&receiver.id).cloned() else {
            return;
        };
        let Some(value_ty) = self.sema.expr_types.get(&value.id).cloned() else {
            return;
        };

        let Type::Channel(element_ty) = channel_ty else {
            return;
        };

        if matches!(element_ty.as_ref(), Type::Unknown | Type::TypeVar(_)) {
            let Some(symbol_id) = self.sema.symbol_refs.get(&receiver.id).copied() else {
                return;
            };
            if matches!(value_ty, Type::Unknown | Type::TypeVar(_))
                || !self.refine_unknown_channel_alias_group(symbol_id, value_ty.clone())
            {
                return;
            }
            let refined = Type::Channel(Box::new(value_ty));
            self.sema.expr_types.insert(receiver.id, refined);
            return;
        }

        if !self.storage_value_compatible(&value_ty, element_ty.as_ref()) {
            self.env.record_error(CheckerError::TypeMismatchContext {
                context: TypeContext::Argument,
                expected: *element_ty,
                got: value_ty,
                span: value.span.clone(),
            });
        }
    }

    /// An inferred `chan()` also learns its element type when it flows into a
    /// concrete `Channel<T>` parameter. This is the receive-only counterpart
    /// of first-send refinement: without it, a caller that delegates all sends
    /// to a worker leaves its local select binder as `unknown`.
    pub(super) fn refine_channel_from_expected(&mut self, receiver: &Expression, expected: &Type) {
        let Type::Channel(expected_element) = expected else {
            return;
        };
        if matches!(expected_element.as_ref(), Type::Unknown | Type::TypeVar(_)) {
            return;
        }
        let Some(Type::Channel(actual_element)) = self.sema.expr_types.get(&receiver.id) else {
            return;
        };
        if !matches!(actual_element.as_ref(), Type::Unknown | Type::TypeVar(_)) {
            return;
        }
        let Some(symbol_id) = self.sema.symbol_refs.get(&receiver.id).copied() else {
            return;
        };
        let element = expected_element.as_ref().clone();
        if !self.refine_unknown_channel_alias_group(symbol_id, element.clone()) {
            return;
        }
        let refined = Type::Channel(Box::new(element));
        self.sema.expr_types.insert(receiver.id, refined);
    }

    /// `recv(ch)` has the payload type of `ch`, unlike the erased runtime
    /// return type stored in the builtin function signature.
    pub(super) fn channel_receive_type(&self, receiver: &Expression) -> Option<Type> {
        match self.sema.expr_types.get(&receiver.id) {
            Some(Type::Channel(element)) => Some(element.as_ref().clone()),
            _ => None,
        }
    }

    /// Get the bounds for a type parameter, if it exists
    #[allow(dead_code)]
    pub(super) fn get_type_param_bounds(&self, name: &str) -> Option<&Vec<String>> {
        self.current_type_params.get(name)
    }

    /// Check if a type parameter has a specific bound (trait)
    pub(super) fn type_param_has_bound(&self, type_param: &str, bound: &str) -> bool {
        self.current_type_params
            .get(type_param)
            .map(|bounds| bounds.iter().any(|b| b == bound))
            .unwrap_or(false)
    }

    /// Check whether a type is a type parameter carrying at least one of the
    /// given trait bounds. Used to permit operations on bounded generics
    /// (e.g. `T: Numeric` may use arithmetic) while still rejecting unbounded
    /// type parameters.
    pub(super) fn type_param_satisfies_any_bound(&self, ty: &Type, bounds: &[&str]) -> bool {
        match ty {
            Type::TypeParam(name) => bounds.iter().any(|b| self.type_param_has_bound(name, b)),
            _ => false,
        }
    }

    /// True if a type is an unbounded type parameter (or a type parameter that
    /// lacks every one of the supplied bounds) and therefore cannot support the
    /// requested operation.
    pub(super) fn is_unsatisfied_type_param(&self, ty: &Type, bounds: &[&str]) -> bool {
        ty.is_type_param() && !self.type_param_satisfies_any_bound(ty, bounds)
    }
}

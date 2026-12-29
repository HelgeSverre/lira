//! Declaration registration, class/trait validation, and statement type checking.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::suggest::best_suggestion;
use super::{ImplMethod, Symbol, SymbolKind, Type, TypeChecker, TypeDef, TypeDefKind};
use crate::ast::*;
use crate::collections::{HashMap, HashSet};
use crate::errors::{CheckerError, TypeContext};
use crate::ids::SymbolId;

impl TypeChecker {
    /// Register type names for forward references (first pass)
    pub(super) fn register_type_name(&mut self, stmt: &Statement) {
        match &stmt.kind {
            StatementKind::ClassDecl { name, .. } => {
                // Register placeholder type definition
                self.env.define_type(TypeDef {
                    name: name.clone(),
                    kind: TypeDefKind::Class {
                        parent: None,
                        interfaces: vec![],
                        fields: vec![],
                        methods: vec![],
                    },
                });
            }
            StatementKind::StructDecl {
                name, type_params, ..
            } => {
                self.env.register_generic_type(
                    name,
                    type_params.iter().map(|param| param.name.clone()).collect(),
                );
                // Register placeholder type definition
                self.env.define_type(TypeDef {
                    name: name.clone(),
                    kind: TypeDefKind::Struct {
                        fields: vec![],
                        methods: vec![],
                    },
                });
            }
            StatementKind::EnumDecl {
                name, type_params, ..
            } => {
                self.env.register_generic_type(
                    name,
                    type_params.iter().map(|param| param.name.clone()).collect(),
                );
                self.env.define_type(TypeDef {
                    name: name.clone(),
                    kind: TypeDefKind::Enum { variants: vec![] },
                });
            }
            StatementKind::InterfaceDecl { name, .. } => {
                self.env.define_type(TypeDef {
                    name: name.clone(),
                    kind: TypeDefKind::Interface { methods: vec![] },
                });
            }
            StatementKind::TypeAlias { name, type_expr } => {
                let ty = self.resolve_type_expr(type_expr);
                self.env.define_type(TypeDef {
                    name: name.clone(),
                    kind: TypeDefKind::Alias(ty),
                });
            }
            _ => {}
        }
    }

    /// Validate class override markers and signatures after all class
    /// definitions have been collected.  Override parameters are invariant:
    /// a caller typed against the parent must be able to invoke the child
    /// implementation with exactly the same accepted inputs.  Returns are
    /// covariant, so a child may narrow an inherited class return type (for
    /// example `Animal` -> `Dog`) while still satisfying the parent contract.
    pub(super) fn validate_class_overrides(&mut self, program: &Program) {
        for stmt in &program.statements {
            let StatementKind::ClassDecl {
                name,
                parent: Some(parent),
                methods,
                ..
            } = &stmt.kind
            else {
                continue;
            };

            let parent_methods = self.env.get_class_methods(parent);
            let old_type_name = self.current_type_name.clone();
            self.current_type_name = Some(name.clone());

            for method in methods {
                let StatementKind::FnDecl {
                    name: method_name,
                    params,
                    return_type,
                    is_override,
                    ..
                } = &method.kind
                else {
                    continue;
                };

                let Some((_, parent_signature, _)) = parent_methods
                    .iter()
                    .find(|(parent_name, _, _)| parent_name == method_name)
                else {
                    if *is_override {
                        self.env.error(
                            &method.span,
                            format!(
                                "Method '{}' is marked as override but does not override any parent method",
                                method_name
                            ),
                        );
                    }
                    continue;
                };

                if !*is_override {
                    self.env.error(
                        &method.span,
                        format!(
                            "Method '{}' overrides a parent method but is not marked with 'override'",
                            method_name
                        ),
                    );
                }

                let own_has_self = params.first().is_some_and(|param| param.name == "self");
                let parent_has_self = self
                    .env
                    .declared_method_has_self(parent, method_name)
                    .unwrap_or(false);
                if own_has_self != parent_has_self {
                    self.env.error(
                        &method.span,
                        format!(
                            "Method '{}' override receiver mismatch: expected {} method, got {} method",
                            method_name,
                            if parent_has_self { "instance" } else { "static" },
                            if own_has_self { "instance" } else { "static" }
                        ),
                    );
                }

                let own_params: Vec<Type> = params
                    .iter()
                    .skip(usize::from(own_has_self))
                    .map(|param| self.resolve_type_expr(&param.type_ann))
                    .collect();
                let own_return = return_type
                    .as_ref()
                    .map(|type_expr| self.resolve_type_expr(type_expr))
                    .unwrap_or(Type::Any);
                let Type::Function {
                    params: parent_params,
                    return_type: parent_return,
                    required_params: _,
                } = parent_signature
                else {
                    continue;
                };

                let parent_params = parent_params
                    .get(usize::from(parent_has_self)..)
                    .unwrap_or_default();
                if own_has_self == parent_has_self && own_params.len() != parent_params.len() {
                    self.env.error(
                        &method.span,
                        format!(
                            "Method '{}' override has incompatible arity: expected {} parameters, got {}",
                            method_name,
                            parent_params.len(),
                            own_params.len()
                        ),
                    );
                } else if own_has_self == parent_has_self {
                    let parent_defaults = self
                        .env
                        .declared_method_defaults(parent, method_name)
                        .unwrap_or_else(|| {
                            vec![false; parent_params.len() + usize::from(parent_has_self)]
                        });
                    let own_defaults: Vec<bool> = params
                        .iter()
                        .skip(usize::from(own_has_self))
                        .map(|param| param.default.is_some())
                        .collect();
                    let parent_defaults = parent_defaults
                        .get(usize::from(parent_has_self)..)
                        .unwrap_or(&[]);
                    for (index, (parent_default, own_default)) in
                        parent_defaults.iter().zip(own_defaults.iter()).enumerate()
                    {
                        if *parent_default && !*own_default {
                            self.env.error(
                                &method.span,
                                format!(
                                    "Method '{}' override parameter {} default mismatch: parent parameter has a default, child parameter is required",
                                    method_name,
                                    index + 1
                                ),
                            );
                        }
                    }
                    for (index, (own_param, parent_param)) in
                        own_params.iter().zip(parent_params.iter()).enumerate()
                    {
                        if own_param != parent_param {
                            self.env.error(
                                &method.span,
                                format!(
                                    "Method '{}' override parameter {} type mismatch: expected '{}', got '{}'",
                                    method_name,
                                    index + 1,
                                    parent_param.display_name(),
                                    own_param.display_name()
                                ),
                            );
                        }
                    }
                }

                if !self.override_return_compatible(&own_return, parent_return) {
                    self.env.error(
                        &method.span,
                        format!(
                            "Method '{}' override return type mismatch: expected '{}', got '{}'",
                            method_name,
                            parent_return.display_name(),
                            own_return.display_name()
                        ),
                    );
                }
            }

            self.current_type_name = old_type_name;
        }
    }

    /// Class layouts are parent-prefix layouts in both bytecode and native
    /// code. Reusing an inherited field name would create two physical slots
    /// while source lookup selected only one of them, so reject shadowing (and
    /// duplicate fields in one declaration) before either backend sees it.
    pub(super) fn validate_class_fields(&mut self, program: &Program) {
        for stmt in &program.statements {
            let StatementKind::ClassDecl {
                name,
                parent,
                fields,
                ..
            } = &stmt.kind
            else {
                continue;
            };

            let inherited: HashSet<String> = parent
                .as_deref()
                .map(|parent| {
                    self.env
                        .get_class_fields(parent)
                        .into_iter()
                        .map(|(field, _, _)| field)
                        .collect()
                })
                .unwrap_or_default();
            let mut declared = HashSet::new();
            let is_reactive = self.sema.reactive_classes.contains(name);
            for field in fields {
                if is_reactive && field.name == "__reactive_id" {
                    self.env.error(
                        &field.span,
                        format!(
                            "Field '__reactive_id' in reactive class '{}' is reserved by the compiler",
                            name
                        ),
                    );
                }
                if !declared.insert(field.name.clone()) {
                    self.env.error(
                        &field.span,
                        format!("Duplicate field '{}' in class '{}'", field.name, name),
                    );
                } else if inherited.contains(&field.name) {
                    self.env.error(
                        &field.span,
                        format!(
                            "Field '{}' in class '{}' conflicts with an inherited field",
                            field.name, name
                        ),
                    );
                }
            }
        }
    }

    /// Validate explicit class interface declarations after all definitions
    /// and impl methods have been collected.  Structural compatibility remains
    /// available even when a class omits the declaration entirely.
    pub(super) fn validate_class_interfaces(&mut self, program: &Program) {
        for stmt in &program.statements {
            let StatementKind::ClassDecl {
                name, interfaces, ..
            } = &stmt.kind
            else {
                continue;
            };

            for interface_name in interfaces {
                let Some(type_def) = self.env.lookup_type(interface_name).cloned() else {
                    self.env.error(
                        &stmt.span,
                        format!(
                            "Class '{}' declares unknown interface '{}'",
                            name, interface_name
                        ),
                    );
                    continue;
                };
                let TypeDefKind::Interface { methods } = type_def.kind else {
                    self.env.error(
                        &stmt.span,
                        format!(
                            "Class '{}' declares '{}', but '{}' is not an interface",
                            name, interface_name, interface_name
                        ),
                    );
                    continue;
                };

                for (method_name, required) in methods {
                    let Some(implemented) =
                        self.instance_method_type(&Type::Class(name.clone()), &method_name)
                    else {
                        self.env.error(
                            &stmt.span,
                            format!(
                                "Class '{}' does not satisfy interface '{}': missing instance method '{}'",
                                name, interface_name, method_name
                            ),
                        );
                        continue;
                    };
                    let actual_defaults =
                        self.instance_method_default_mask(&Type::Class(name.clone()), &method_name);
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
                        self.env.error(
                            &stmt.span,
                            format!(
                                "Class '{}' does not satisfy interface '{}': method '{}' has an incompatible signature",
                                name, interface_name, method_name
                            ),
                        );
                    }
                }
            }
        }
    }

    /// Reject cyclic class inheritance before any inherited member lookup can
    /// traverse the malformed graph. The walk is deterministic (source order
    /// with lexicographically canonicalized cycle names) and reports one
    /// diagnostic per distinct cycle.
    pub(super) fn validate_class_inheritance_cycles(&mut self, program: &Program) {
        let class_names: Vec<(String, Span)> = program
            .statements
            .iter()
            .filter_map(|stmt| match &stmt.kind {
                StatementKind::ClassDecl { name, .. } => Some((name.clone(), stmt.span.clone())),
                _ => None,
            })
            .collect();
        let class_spans: HashMap<String, Span> = class_names.iter().cloned().collect();
        let mut reported = HashSet::new();

        for (start, start_span) in class_names {
            let mut path: Vec<String> = Vec::new();
            let mut positions: HashMap<String, usize> = HashMap::new();
            let mut current = start;

            loop {
                if let Some(&cycle_start) = positions.get(&current) {
                    let cycle = &path[cycle_start..];
                    let mut canonical = cycle.to_vec();
                    if let Some((rotation, _)) = canonical
                        .iter()
                        .enumerate()
                        .min_by(|(_, left), (_, right)| left.cmp(right))
                    {
                        canonical.rotate_left(rotation);
                    }
                    let key = canonical.join("\u{1f}");
                    if reported.insert(key) {
                        let mut rendered = canonical.join(" -> ");
                        rendered.push_str(" -> ");
                        rendered.push_str(&canonical[0]);
                        let cycle_span = class_spans.get(&canonical[0]).unwrap_or(&start_span);
                        self.env.error(
                            cycle_span,
                            format!("Inheritance cycle detected: {}", rendered),
                        );
                    }
                    break;
                }
                positions.insert(current.clone(), path.len());
                path.push(current.clone());

                let Some(type_def) = self.env.lookup_type(&current) else {
                    break;
                };
                let TypeDefKind::Class { parent, .. } = &type_def.kind else {
                    break;
                };
                let Some(parent) = parent else {
                    break;
                };
                current = parent.clone();
            }
        }
    }

    /// Resolve inline method signatures while both the owner and method-local
    /// type parameters are in scope.  The signature retained in `TypeDef` is
    /// later used for member lookup and generic call inference.
    pub(super) fn collect_declared_method_types(
        &mut self,
        owner: &str,
        methods: &[Statement],
    ) -> Vec<(String, Type, bool)> {
        let mut seen = HashSet::new();
        methods
            .iter()
            .filter_map(|method| {
                let StatementKind::FnDecl {
                    name,
                    type_params,
                    params,
                    return_type,
                    is_public,
                    ..
                } = &method.kind
                else {
                    return None;
                };

                if !seen.insert(name.clone()) {
                    self.env.error(
                        &method.span,
                        format!("Duplicate method '{}' in type '{}'", name, owner),
                    );
                    return None;
                }

                let mut type_param_scope = self.current_type_params.clone();
                type_param_scope.extend(
                    type_params
                        .iter()
                        .map(|param| (param.name.clone(), param.bounds.clone())),
                );
                let old_type_params =
                    core::mem::replace(&mut self.current_type_params, type_param_scope);
                let param_types = params
                    .iter()
                    .map(|param| self.resolve_type_expr(&param.type_ann))
                    .collect();
                let return_type = return_type
                    .as_ref()
                    .map(|ty| self.resolve_type_expr(ty))
                    .unwrap_or(Type::Any);
                self.current_type_params = old_type_params;

                self.env.register_generic_method(
                    owner,
                    name,
                    type_params.iter().map(|param| param.name.clone()).collect(),
                );

                Some((
                    name.clone(),
                    Type::Function {
                        required_params: params
                            .iter()
                            .filter(|param| param.default.is_none())
                            .count(),
                        params: param_types,
                        return_type: Box::new(return_type),
                    },
                    *is_public,
                ))
            })
            .collect()
    }

    /// Record `@reactive` / `@state` classes in `SemanticTables::reactive_classes`
    /// and propagate reactivity down the inheritance chain so subclasses of a
    /// reactive class automatically inherit fine-grained field tracking.
    pub(super) fn collect_reactive_classes(&mut self, program: &Program) {
        let mut direct_reactive = HashSet::new();
        let mut class_parents: HashMap<String, Option<String>> = HashMap::new();

        for stmt in &program.statements {
            if let StatementKind::ClassDecl {
                name,
                parent,
                is_reactive,
                ..
            } = &stmt.kind
            {
                class_parents.insert(name.clone(), parent.clone());
                if *is_reactive {
                    direct_reactive.insert(name.clone());
                }
            }
        }

        self.sema.reactive_classes.clear();
        for class_name in class_parents.keys() {
            let mut visited = HashSet::new();
            let mut current = Some(class_name.as_str());
            let mut reactive = false;
            while let Some(name) = current {
                if !visited.insert(name) {
                    break;
                }
                if direct_reactive.contains(name) {
                    reactive = true;
                    break;
                }
                current = class_parents.get(name).and_then(|parent| parent.as_deref());
            }
            if reactive {
                self.sema.reactive_classes.insert(class_name.clone());
            }
        }
    }

    pub(super) fn collect_type_def(&mut self, stmt: &Statement) {
        match &stmt.kind {
            StatementKind::ClassDecl {
                name,
                parent,
                interfaces,
                fields,
                methods,
                ..
            } => {
                // Set current type name for Self resolution
                let old_type_name = self.current_type_name.clone();
                self.current_type_name = Some(name.clone());

                // Validate parent class exists
                if let Some(parent_name) = parent {
                    if self.env.lookup_type(parent_name).is_none() {
                        let suggestion = best_suggestion(parent_name, self.env.class_names());
                        let message = match suggestion {
                            Some(s) => format!(
                                "Parent class '{}' not found (did you mean '{}'?)",
                                parent_name, s
                            ),
                            None => format!("Parent class '{}' not found", parent_name),
                        };
                        self.env.error(&stmt.span, message);
                    } else if let Some(type_def) = self.env.lookup_type(parent_name) {
                        if !matches!(type_def.kind, TypeDefKind::Class { .. }) {
                            self.env.error(
                                &stmt.span,
                                format!("'{}' is not a class and cannot be extended", parent_name),
                            );
                        }
                    }
                }

                let field_types: Vec<_> = fields
                    .iter()
                    .map(|f| {
                        (
                            f.name.clone(),
                            self.resolve_type_expr(&f.type_ann),
                            f.is_public,
                        )
                    })
                    .collect();
                let method_types = self.collect_declared_method_types(name, methods);

                self.env.define_type(TypeDef {
                    name: name.clone(),
                    kind: TypeDefKind::Class {
                        parent: parent.clone(),
                        interfaces: interfaces.clone(),
                        fields: field_types,
                        methods: method_types,
                    },
                });

                for method in methods {
                    if let StatementKind::FnDecl {
                        name: method_name,
                        params,
                        ..
                    } = &method.kind
                    {
                        let has_self = params.first().is_some_and(|param| param.name == "self");
                        self.env
                            .register_declared_method_receiver(name, method_name, has_self);
                        self.env.register_declared_method_defaults(
                            name,
                            method_name,
                            params.iter().map(|param| param.default.is_some()).collect(),
                        );
                        self.env.register_declared_method_param_names(
                            name,
                            method_name,
                            params.iter().map(|param| param.name.clone()).collect(),
                        );
                    }
                }

                self.current_type_name = old_type_name;
            }
            StatementKind::StructDecl {
                name,
                type_params,
                fields,
                methods,
            } => {
                // Set current type name for Self resolution
                let old_type_name = self.current_type_name.clone();
                self.current_type_name = Some(name.clone());

                // Set current type params for generic structs
                let old_type_params = core::mem::replace(
                    &mut self.current_type_params,
                    type_params
                        .iter()
                        .map(|tp| (tp.name.clone(), tp.bounds.clone()))
                        .collect(),
                );

                let field_types: Vec<_> = fields
                    .iter()
                    .map(|f| {
                        (
                            f.name.clone(),
                            self.resolve_type_expr(&f.type_ann),
                            f.is_public,
                        )
                    })
                    .collect();
                let method_types = self.collect_declared_method_types(name, methods);

                self.env.define_type(TypeDef {
                    name: name.clone(),
                    kind: TypeDefKind::Struct {
                        fields: field_types,
                        methods: method_types,
                    },
                });

                for method in methods {
                    if let StatementKind::FnDecl {
                        name: method_name,
                        params,
                        ..
                    } = &method.kind
                    {
                        let has_self = params.first().is_some_and(|param| param.name == "self");
                        self.env
                            .register_declared_method_receiver(name, method_name, has_self);
                        self.env.register_declared_method_defaults(
                            name,
                            method_name,
                            params.iter().map(|param| param.default.is_some()).collect(),
                        );
                        self.env.register_declared_method_param_names(
                            name,
                            method_name,
                            params.iter().map(|param| param.name.clone()).collect(),
                        );
                    }
                }

                // Restore old type name and type params
                self.current_type_name = old_type_name;
                self.current_type_params = old_type_params;
            }
            StatementKind::EnumDecl {
                name,
                type_params,
                variants,
            } => {
                // Set current type params so variant payloads referencing a
                // type param (e.g. Some(T)) resolve to an erased Type::TypeParam.
                let old_type_params = core::mem::replace(
                    &mut self.current_type_params,
                    type_params
                        .iter()
                        .map(|tp| (tp.name.clone(), tp.bounds.clone()))
                        .collect(),
                );

                let variant_types: Vec<_> = variants
                    .iter()
                    .map(|v| {
                        let field_types: Vec<_> =
                            v.fields.iter().map(|t| self.resolve_type_expr(t)).collect();
                        (v.name.clone(), field_types)
                    })
                    .collect();

                self.env.define_type(TypeDef {
                    name: name.clone(),
                    kind: TypeDefKind::Enum {
                        variants: variant_types,
                    },
                });

                self.current_type_params = old_type_params;
            }
            StatementKind::InterfaceDecl { name, methods } => {
                // Interface methods are instance methods.  Resolve `Self`
                // under the interface owner and retain one canonical receiver
                // slot whether or not the source wrote `self`/`this`.
                let old_type_name = self.current_type_name.replace(name.clone());
                let mut seen = HashSet::new();
                let method_types: Vec<_> = methods
                    .iter()
                    .filter_map(|m| {
                        if !seen.insert(m.name.clone()) {
                            self.env.error(
                                &m.span,
                                format!("Duplicate method '{}' in interface '{}'", m.name, name),
                            );
                            return None;
                        }
                        let has_explicit_receiver =
                            m.params.first().is_some_and(|param| param.name == "self");
                        let explicit_params =
                            m.params.iter().skip(usize::from(has_explicit_receiver));
                        let param_types: Vec<_> = core::iter::once(Type::Interface(name.clone()))
                            .chain(
                                explicit_params
                                    .clone()
                                    .map(|p| self.resolve_type_expr(&p.type_ann)),
                            )
                            .collect();
                        let ret = m
                            .return_type
                            .as_ref()
                            .map(|t| self.resolve_type_expr(t))
                            .unwrap_or(Type::Any);
                        let required_params = 1 + explicit_params
                            .filter(|param| param.default.is_none())
                            .count();
                        Some((
                            m.name.clone(),
                            Type::Function {
                                params: param_types,
                                return_type: Box::new(ret),
                                required_params,
                            },
                        ))
                    })
                    .collect();
                self.current_type_name = old_type_name;

                let mut registered = HashSet::new();
                for method in methods {
                    if !registered.insert(method.name.clone()) {
                        continue;
                    }
                    let has_explicit_receiver = method
                        .params
                        .first()
                        .is_some_and(|param| param.name == "self");
                    let default_mask = core::iter::once(false)
                        .chain(
                            method
                                .params
                                .iter()
                                .skip(usize::from(has_explicit_receiver))
                                .map(|param| param.default.is_some()),
                        )
                        .collect();
                    self.env
                        .register_declared_method_receiver(name, &method.name, true);
                    self.env
                        .register_declared_method_defaults(name, &method.name, default_mask);
                    self.env.register_declared_method_param_names(
                        name,
                        &method.name,
                        core::iter::once("self".to_string())
                            .chain(
                                method
                                    .params
                                    .iter()
                                    .skip(usize::from(has_explicit_receiver))
                                    .map(|param| param.name.clone()),
                            )
                            .collect(),
                    );
                }

                self.env.define_type(TypeDef {
                    name: name.clone(),
                    kind: TypeDefKind::Interface {
                        methods: method_types,
                    },
                });
            }
            StatementKind::TypeAlias { name, type_expr } => {
                let ty = self.resolve_type_expr(type_expr);
                self.env.define_type(TypeDef {
                    name: name.clone(),
                    kind: TypeDefKind::Alias(ty),
                });
            }
            _ => {}
        }
    }

    /// Collect impl blocks and trait definitions (third pass)
    pub(super) fn collect_impl_block(&mut self, stmt: &Statement) {
        match &stmt.kind {
            StatementKind::TraitDecl {
                name,
                type_params: _,
                supertraits: _,
                methods,
                is_public: _,
            } => {
                // Use trait name as placeholder for Self in trait method signatures
                // Self will be resolved to the actual type when the trait is implemented
                let old_type_name = self.current_type_name.clone();
                self.current_type_name = Some("Self".to_string());

                let trait_methods: Vec<ImplMethod> = methods
                    .iter()
                    .map(|m| {
                        let param_types: Vec<_> = m
                            .params
                            .iter()
                            .map(|p| (p.name.clone(), self.resolve_type_expr(&p.type_ann)))
                            .collect();
                        let ret = m
                            .return_type
                            .as_ref()
                            .map(|t| self.resolve_type_expr(t))
                            .unwrap_or(Type::Any);
                        ImplMethod {
                            name: m.name.clone(),
                            params: param_types,
                            return_type: ret,
                            has_self: m.has_self,
                            required_params: m
                                .params
                                .iter()
                                .filter(|param| param.default.is_none())
                                .count(),
                            default_params: m
                                .params
                                .iter()
                                .map(|param| param.default.is_some())
                                .collect(),
                        }
                    })
                    .collect();
                self.env.add_trait(name, trait_methods);

                self.current_type_name = old_type_name;
            }
            StatementKind::ImplDecl {
                trait_name,
                type_name,
                type_params,
                methods,
            } => {
                // Reject `impl` blocks on a class. Classes dispatch dynamically
                // (methods attached to each instance) so virtual overrides work;
                // an impl block would register the methods for static dispatch,
                // silently defeating overrides and colliding in the function
                // table. Classes must define methods inline instead.
                let canonical_owner = self.canonical_owner_type(type_name);
                let target_is_class = matches!(&canonical_owner, Type::Class(_));
                if target_is_class {
                    self.env.error(
                        &stmt.span,
                        format!(
                            "`impl` blocks are not supported on classes; define methods inline \
                             inside `class {type_name} {{ ... }}` instead"
                        ),
                    );
                    return;
                }

                // Set current type name for Self resolution
                let old_type_name = self.current_type_name.clone();
                self.current_type_name = Some(type_name.clone());

                // Type parameters declared on the impl block itself (e.g.
                // `impl<T> Box<T>`). These are in scope for every method's
                // signature. Generics are erased, so resolving to `TypeParam`
                // (Any-compatible) is sufficient — codegen is unchanged.
                let impl_type_params: HashMap<String, Vec<String>> = type_params
                    .iter()
                    .map(|tp| (tp.name.clone(), tp.bounds.clone()))
                    .collect();

                // Collect all implemented methods
                let mut impl_methods: Vec<ImplMethod> = Vec::new();
                for method in methods {
                    if let StatementKind::FnDecl {
                        name,
                        type_params: method_type_params,
                        params,
                        return_type,
                        ..
                    } = &method.kind
                    {
                        // Scope = impl type params + the method's own type
                        // params (the method shadows the impl on collision).
                        let mut scope = impl_type_params.clone();
                        for tp in method_type_params {
                            scope.insert(tp.name.clone(), tp.bounds.clone());
                        }
                        let old_type_params =
                            core::mem::replace(&mut self.current_type_params, scope);

                        let has_self = params.first().map(|p| p.name == "self").unwrap_or(false);
                        let param_types: Vec<_> = params
                            .iter()
                            .map(|p| (p.name.clone(), self.resolve_type_expr(&p.type_ann)))
                            .collect();
                        let ret = return_type
                            .as_ref()
                            .map(|t| self.resolve_type_expr(t))
                            .unwrap_or(Type::Any);

                        self.current_type_params = old_type_params;

                        impl_methods.push(ImplMethod {
                            name: name.clone(),
                            params: param_types,
                            return_type: ret,
                            has_self,
                            required_params: params
                                .iter()
                                .filter(|param| param.default.is_none())
                                .count(),
                            default_params: params
                                .iter()
                                .map(|param| param.default.is_some())
                                .collect(),
                        });
                        self.env.register_generic_method(
                            &self.canonical_impl_owner(type_name),
                            name,
                            method_type_params
                                .iter()
                                .map(|param| param.name.clone())
                                .collect(),
                        );
                    }
                }

                // If this is a trait impl, verify completeness
                if let Some(trait_nm) = trait_name {
                    if let Some(trait_methods) = self.env.get_trait(trait_nm).cloned() {
                        // Check for missing methods
                        for trait_method in &trait_methods {
                            let impl_method =
                                impl_methods.iter().find(|m| m.name == trait_method.name);

                            match impl_method {
                                None => {
                                    // Method missing from implementation
                                    self.env.error(
                                        &stmt.span,
                                        format!(
                                            "trait `{}` requires method `{}` but it is not implemented for `{}`",
                                            trait_nm, trait_method.name, type_name
                                        ),
                                    );
                                }
                                Some(impl_m) => {
                                    // Verify signature matches
                                    self.verify_method_signature(
                                        &stmt.span,
                                        trait_nm,
                                        type_name,
                                        trait_method,
                                        impl_m,
                                    );
                                }
                            }
                        }

                        // Store the trait implementation
                        self.env.add_trait_impl(
                            trait_nm,
                            &canonical_owner.display_name(),
                            impl_methods.clone(),
                        );
                    } else {
                        // Trait doesn't exist
                        let suggestion = best_suggestion(trait_nm, self.env.trait_names());
                        let message = match suggestion {
                            Some(s) => format!(
                                "trait `{}` is not defined (did you mean '{}'?)",
                                trait_nm, s
                            ),
                            None => format!("trait `{}` is not defined", trait_nm),
                        };
                        self.env.error(&stmt.span, message);
                    }
                }

                // Add all methods to impl_methods for method resolution
                for impl_method in impl_methods {
                    if self
                        .env
                        .lookup_method(&canonical_owner.display_name(), &impl_method.name)
                        .is_some()
                    {
                        self.env.error(
                            &stmt.span,
                            format!(
                                "duplicate impl method `{}` for `{}` (aliases resolve to the same owner)",
                                impl_method.name,
                                canonical_owner.display_name()
                            ),
                        );
                    } else {
                        self.env
                            .add_impl_method(&canonical_owner.display_name(), impl_method);
                    }
                }

                self.current_type_name = old_type_name;
            }
            _ => {}
        }
    }

    /// Verify that a method implementation matches the trait method signature
    pub(super) fn verify_method_signature(
        &mut self,
        span: &Span,
        trait_name: &str,
        type_name: &str,
        trait_method: &ImplMethod,
        impl_method: &ImplMethod,
    ) {
        // Check has_self matches
        if trait_method.has_self != impl_method.has_self {
            let expected = if trait_method.has_self {
                "a `self` receiver"
            } else {
                "no `self` receiver"
            };
            let got = if impl_method.has_self {
                "has `self`"
            } else {
                "has no `self`"
            };
            self.env.error(
                span,
                format!(
                    "method `{}` in impl `{}` for `{}` has wrong receiver: expected {}, but {}",
                    impl_method.name, trait_name, type_name, expected, got
                ),
            );
            return;
        }

        // Get params to compare (skip 'self' if present)
        let trait_params: Vec<_> = trait_method
            .params
            .iter()
            .filter(|(name, _)| name != "self")
            .collect();
        let impl_params: Vec<_> = impl_method
            .params
            .iter()
            .filter(|(name, _)| name != "self")
            .collect();

        // Check parameter count
        if trait_params.len() != impl_params.len() {
            self.env.error(
                span,
                format!(
                    "method `{}` in impl `{}` for `{}` has wrong number of parameters: expected {}, got {}",
                    impl_method.name, trait_name, type_name, trait_params.len(), impl_params.len()
                ),
            );
            return;
        }

        // Check each parameter type (resolve Self to actual type)
        for (i, ((_, trait_ty), (_, impl_ty))) in
            trait_params.iter().zip(impl_params.iter()).enumerate()
        {
            let resolved_trait_ty = self.resolve_self_type(trait_ty, type_name);
            if !self.types_compatible(&resolved_trait_ty, impl_ty) {
                self.env.error(
                    span,
                    format!(
                        "method `{}` in impl `{}` for `{}` has wrong type for parameter {}: expected `{}`, got `{}`",
                        impl_method.name, trait_name, type_name, i + 1,
                        resolved_trait_ty.display_name(), impl_ty.display_name()
                    ),
                );
            }
        }

        // Check return type
        let resolved_trait_ret = self.resolve_self_type(&trait_method.return_type, type_name);
        if !self.types_compatible(&resolved_trait_ret, &impl_method.return_type) {
            self.env.error(
                span,
                format!(
                    "method `{}` in impl `{}` for `{}` has wrong return type: expected `{}`, got `{}`",
                    impl_method.name, trait_name, type_name,
                    resolved_trait_ret.display_name(), impl_method.return_type.display_name()
                ),
            );
        }
    }

    /// Resolve an `impl`/declaration owner to its source-facing type. Built-in
    /// names are aliases in the type environment, so they must retain their
    /// primitive representation rather than becoming nominal structs.
    pub(super) fn owner_type(&self, type_name: &str) -> Type {
        if let Some(inner) = type_name
            .strip_prefix('[')
            .and_then(|name| name.strip_suffix(']'))
        {
            return Type::Array(Box::new(self.owner_type(inner)));
        }
        if self.current_type_params.contains_key(type_name) {
            return Type::TypeParam(type_name.to_string());
        }
        match self
            .env
            .lookup_type(type_name)
            .map(|definition| &definition.kind)
        {
            Some(TypeDefKind::Alias(ty)) => ty.clone(),
            Some(TypeDefKind::Class { .. }) => Type::Class(type_name.to_string()),
            Some(TypeDefKind::Struct { .. }) => Type::Struct(type_name.to_string()),
            Some(TypeDefKind::Enum { .. }) => Type::Enum(type_name.to_string()),
            Some(TypeDefKind::Interface { .. }) => Type::Interface(type_name.to_string()),
            None => Type::Struct(type_name.to_string()),
        }
    }

    /// Resolve an impl owner through every alias while retaining the nominal
    /// kind of its underlying declaration. Dispatch keys use this canonical
    /// type, so `impl Alias` and `impl Underlying` cannot diverge.
    pub(super) fn canonical_owner_type(&self, type_name: &str) -> Type {
        fn resolve(checker: &TypeChecker, ty: Type, seen: &mut HashSet<String>) -> Type {
            match ty {
                Type::Array(inner) => Type::Array(Box::new(resolve(checker, *inner, seen))),
                Type::Struct(name)
                | Type::Class(name)
                | Type::Enum(name)
                | Type::Interface(name) => {
                    if seen.insert(name.clone()) {
                        if let Some(TypeDef {
                            kind: TypeDefKind::Alias(target),
                            ..
                        }) = checker.env.lookup_type(&name)
                        {
                            return resolve(checker, target.clone(), seen);
                        }
                    }
                    match checker
                        .env
                        .lookup_type(&name)
                        .map(|definition| &definition.kind)
                    {
                        Some(TypeDefKind::Class { .. }) => Type::Class(name),
                        Some(TypeDefKind::Struct { .. }) => Type::Struct(name),
                        Some(TypeDefKind::Enum { .. }) => Type::Enum(name),
                        Some(TypeDefKind::Interface { .. }) => Type::Interface(name),
                        _ => Type::Struct(name),
                    }
                }
                other => other,
            }
        }

        resolve(self, self.owner_type(type_name), &mut HashSet::new())
    }

    pub(super) fn canonical_impl_owner(&self, type_name: &str) -> String {
        self.canonical_owner_type(type_name).display_name()
    }

    /// The concrete source type for `Self`/`this` in the current owner scope.
    /// Generic owners retain their declared arguments; built-in aliases retain
    /// their primitive representation through [`Self::owner_type`].
    pub(super) fn current_owner_type(&mut self, type_name: &str) -> Type {
        if let Some(params) = self
            .env
            .generic_type_params(type_name)
            .map(<[String]>::to_vec)
        {
            self.make_generic_type(type_name, params.into_iter().map(Type::TypeParam).collect())
        } else {
            self.owner_type(type_name)
        }
    }

    /// Resolve Self type in a type to the actual implementing type.
    pub(super) fn resolve_self_type(&self, ty: &Type, type_name: &str) -> Type {
        match ty {
            // Self can be stored as TypeParam("Self") or a nominal placeholder.
            Type::TypeParam(name) if name == "Self" => self.owner_type(type_name),
            Type::Struct(name) if name == "Self" => self.owner_type(type_name),
            Type::Class(name) if name == "Self" => self.owner_type(type_name),
            Type::Optional(inner) => {
                Type::Optional(Box::new(self.resolve_self_type(inner, type_name)))
            }
            Type::Array(inner) => Type::Array(Box::new(self.resolve_self_type(inner, type_name))),
            Type::Channel(inner) => {
                Type::Channel(Box::new(self.resolve_self_type(inner, type_name)))
            }
            Type::Function {
                params,
                return_type,
                required_params,
            } => Type::Function {
                params: params
                    .iter()
                    .map(|p| self.resolve_self_type(p, type_name))
                    .collect(),
                return_type: Box::new(self.resolve_self_type(return_type, type_name)),
                required_params: *required_params,
            },
            _ => ty.clone(),
        }
    }

    /// Register function signatures for forward references (fourth pass)
    /// This allows mutual recursion: fn a() { b() } fn b() { a() }
    pub(super) fn register_function_signature(&mut self, stmt: &Statement) {
        match &stmt.kind {
            StatementKind::FnDecl {
                name,
                type_params,
                params,
                return_type,
                ..
            } => {
                if self.declared_extern_fns.contains(name) {
                    self.env.error(
                        &stmt.span,
                        format!(
                            "Function '{}' conflicts with an 'extern fn' declaration of the same name",
                            name
                        ),
                    );
                    return;
                }
                self.declared_functions.insert(name.clone());

                // Set current type params for generic functions
                let old_type_params = core::mem::replace(
                    &mut self.current_type_params,
                    type_params
                        .iter()
                        .map(|tp| (tp.name.clone(), tp.bounds.clone()))
                        .collect(),
                );

                // Build the function type from params and return type
                let param_types: Vec<Type> = params
                    .iter()
                    .map(|p| self.resolve_type_expr(&p.type_ann))
                    .collect();

                // Count required parameters (those without defaults)
                let required_count = params.iter().filter(|p| p.default.is_none()).count();

                let ret_type = return_type
                    .as_ref()
                    .map(|t| self.resolve_type_expr(t))
                    .unwrap_or(Type::Any);

                // Restore old type params
                self.current_type_params = old_type_params;

                // Register the function in the environment
                let fn_ty = Type::Function {
                    params: param_types,
                    return_type: Box::new(ret_type),
                    required_params: required_count,
                };
                let sym_id = self.env.define(Symbol {
                    id: SymbolId(0),
                    name: name.clone(),
                    ty: fn_ty.clone(),
                    mutable: false,
                    kind: SymbolKind::Function,
                });
                // Link the `fn` declaration node so a cursor on the function name
                // resolves to this binding (rename-on-definition).
                self.record_decl(
                    sym_id,
                    name,
                    fn_ty,
                    crate::sema::SymbolKind::Function,
                    stmt.id,
                );

                // Record parameter names so call sites can resolve named arguments.
                let param_names: Vec<String> = params.iter().map(|p| p.name.clone()).collect();
                self.env.register_fn_param_names(name, param_names);

                // Record which parameters have defaults so named-argument resolution
                // can distinguish a legally-skipped defaulted slot from a missing
                // required one.
                let param_has_default: Vec<bool> =
                    params.iter().map(|p| p.default.is_some()).collect();
                self.env.register_fn_param_defaults(name, param_has_default);

                // Register generic function type parameters for monomorphization
                if !type_params.is_empty() {
                    let type_param_names: Vec<String> =
                        type_params.iter().map(|tp| tp.name.clone()).collect();
                    self.env.register_generic_function(name, type_param_names);
                }
            }
            StatementKind::ExternFn {
                name,
                params,
                return_type,
                ..
            } => {
                if self.declared_extern_fns.contains(name) {
                    self.env.error(
                        &stmt.span,
                        format!("Duplicate 'extern fn' declaration '{}'", name),
                    );
                    return;
                }
                if self.declared_functions.contains(name) {
                    self.env.error(
                        &stmt.span,
                        format!(
                            "Extern function '{}' conflicts with an existing function declaration",
                            name
                        ),
                    );
                    return;
                }
                self.declared_extern_fns.insert(name.clone());

                let mut seen_params = HashSet::new();
                for param in params {
                    if !seen_params.insert(param.name.as_str()) {
                        self.env.error(
                            &param.span,
                            format!(
                                "Duplicate parameter '{}' in extern function '{}'",
                                param.name, name
                            ),
                        );
                    }
                }

                let param_types: Vec<Type> = params
                    .iter()
                    .map(|p| self.resolve_type_expr(&p.type_ann))
                    .collect();
                let required_count = params.iter().filter(|p| p.default.is_none()).count();
                let ret_type = return_type
                    .as_ref()
                    .map(|t| self.resolve_type_expr(t))
                    .unwrap_or(Type::Void);

                let fn_ty = Type::Function {
                    params: param_types,
                    return_type: Box::new(ret_type),
                    required_params: required_count,
                };
                let sym_id = self.env.define(Symbol {
                    id: SymbolId(0),
                    name: name.clone(),
                    ty: fn_ty.clone(),
                    mutable: false,
                    kind: SymbolKind::Function,
                });
                self.record_decl(
                    sym_id,
                    name,
                    fn_ty,
                    crate::sema::SymbolKind::Function,
                    stmt.id,
                );

                let param_names: Vec<String> = params.iter().map(|p| p.name.clone()).collect();
                self.env.register_fn_param_names(name, param_names);

                let param_has_default: Vec<bool> =
                    params.iter().map(|p| p.default.is_some()).collect();
                self.env.register_fn_param_defaults(name, param_has_default);
            }
            _ => {}
        }
    }

    /// The type a block gives back through `return`, if it has one.
    ///
    /// Used for a lambda whose body is a block: the block itself has no value,
    /// but the lambda's type is whatever its `return` produces. Only the
    /// straight-line and branching shapes are followed; a `return` buried in a
    /// loop or a match arm leaves the type alone rather than guessing.
    pub(super) fn block_return_type(&self, block: &Block) -> Option<Type> {
        for stmt in &block.statements {
            match &stmt.kind {
                StatementKind::Return(Some(expr)) => {
                    return self.sema.expr_types.get(&expr.id).cloned();
                }
                StatementKind::If {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    if let Some(ty) = self.block_return_type(then_branch) {
                        return Some(ty);
                    }
                    if let Some(ty) = else_branch.as_ref().and_then(|b| self.block_return_type(b)) {
                        return Some(ty);
                    }
                }
                StatementKind::Block(inner) => {
                    if let Some(ty) = self.block_return_type(inner) {
                        return Some(ty);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Whether an expression is proven not to fall through to its caller.
    ///
    /// Select arms are expressions, but a block expression can contain a
    /// control-flow statement such as `return`, `break`, or `continue`. Such
    /// an arm has no value to unify with the other arms. Keep this analysis
    /// deliberately conservative: only blocks and conditionals whose every
    /// reachable branch terminates are recognized.
    pub(super) fn expression_definitely_terminates(&self, expression: &Expression) -> bool {
        match &expression.kind {
            ExpressionKind::Block(block) => self.block_definitely_terminates(block),
            ExpressionKind::IfExpr {
                then_expr,
                else_expr,
                ..
            } => {
                self.expression_definitely_terminates(then_expr)
                    && self.expression_definitely_terminates(else_expr)
            }
            _ => false,
        }
    }

    pub(super) fn block_definitely_terminates(&self, block: &Block) -> bool {
        block
            .statements
            .iter()
            .any(|statement| self.statement_definitely_terminates(statement))
    }

    pub(super) fn statement_definitely_terminates(&self, statement: &Statement) -> bool {
        match &statement.kind {
            StatementKind::Return(_) | StatementKind::Break(_) | StatementKind::Continue => true,
            StatementKind::Block(block) => self.block_definitely_terminates(block),
            StatementKind::If {
                then_branch,
                else_branch: Some(else_branch),
                ..
            } => {
                self.block_definitely_terminates(then_branch)
                    && self.block_definitely_terminates(else_branch)
            }
            StatementKind::Expression(expression) => {
                self.expression_definitely_terminates(expression)
            }
            _ => false,
        }
    }

    /// Check function bodies nested inside a class, struct, or impl block.
    /// Their owner type parameters remain visible while `check_statement`
    /// adds each method's own parameters.
    pub(super) fn check_declared_method_bodies(&mut self, stmt: &Statement) {
        let (owner, owner_type_params, methods) = match &stmt.kind {
            StatementKind::ClassDecl { name, methods, .. } => (name, &[][..], methods.as_slice()),
            StatementKind::StructDecl {
                name,
                type_params,
                methods,
                ..
            }
            | StatementKind::ImplDecl {
                type_name: name,
                type_params,
                methods,
                ..
            } => (name, type_params.as_slice(), methods.as_slice()),
            _ => return,
        };

        let old_type_name = self.current_type_name.replace(owner.clone());
        let owner_scope = owner_type_params
            .iter()
            .map(|param| (param.name.clone(), param.bounds.clone()))
            .collect();
        let old_type_params = core::mem::replace(&mut self.current_type_params, owner_scope);

        for method in methods {
            self.check_statement(method);
        }

        self.current_type_params = old_type_params;
        self.current_type_name = old_type_name;
    }

    pub(super) fn check_statement(&mut self, stmt: &Statement) {
        match &stmt.kind {
            StatementKind::VarDecl {
                pattern,
                mutable,
                type_ann,
                initializer,
            } => {
                let declared_type = type_ann.as_ref().map(|t| self.resolve_type_expr(t));

                let inferred_type = initializer.as_ref().map(|init| self.check_expression(init));
                let channel_alias_source = initializer
                    .as_ref()
                    .zip(inferred_type.as_ref())
                    .and_then(|(initializer, inferred_type)| {
                        self.unresolved_channel_alias_source(initializer, inferred_type)
                    });

                if let (Some(initializer), Some(inferred_type)) =
                    (initializer.as_ref(), inferred_type.as_ref())
                {
                    if inferred_type.contains_unresolved_mutable_storage()
                        && !Self::is_fresh_unresolved_storage(initializer, inferred_type)
                        && channel_alias_source.is_none()
                    {
                        self.env.error(
                            &initializer.span,
                            "Cannot alias mutable storage before its element type is inferred"
                                .to_string(),
                        );
                    }
                }

                let final_type = match (declared_type, inferred_type) {
                    (Some(decl), Some(init)) => {
                        if initializer.as_ref().is_none_or(|expression| {
                            !self.expression_compatible(expression, &init, &decl)
                        }) {
                            self.record_interface_compatibility_error(&init, &decl, &stmt.span);
                            self.env.record_error(CheckerError::TypeMismatchContext {
                                context: TypeContext::VarInit,
                                expected: decl.clone(),
                                got: init,
                                span: stmt.span.clone(),
                            });
                        }
                        decl
                    }
                    (Some(decl), None) => decl,
                    (None, Some(init)) => init,
                    (None, None) => {
                        self.env.error(
                            &stmt.span,
                            "Cannot infer type without initializer".to_string(),
                        );
                        Type::Unknown
                    }
                };

                // Bind pattern variables with the appropriate types
                self.bind_destructuring_pattern(pattern, &final_type, *mutable, &stmt.span);
                if let (Some(source), PatternKind::Variable(_)) =
                    (channel_alias_source, &pattern.kind)
                {
                    if final_type.contains_unresolved_mutable_storage() {
                        if let Some(alias) = self.sema.symbol_refs.get(&pattern.id).copied() {
                            self.register_unresolved_channel_alias(alias, source);
                        }
                    }
                }
            }

            StatementKind::ConstDecl {
                name,
                type_ann,
                initializer,
            } => {
                let init_type = self.check_expression(initializer);
                let channel_alias_source =
                    self.unresolved_channel_alias_source(initializer, &init_type);

                if init_type.contains_unresolved_mutable_storage()
                    && !Self::is_fresh_unresolved_storage(initializer, &init_type)
                    && channel_alias_source.is_none()
                {
                    self.env.error(
                        &initializer.span,
                        "Cannot alias mutable storage before its element type is inferred"
                            .to_string(),
                    );
                }

                let final_type = if let Some(type_ann) = type_ann {
                    let declared = self.resolve_type_expr(type_ann);
                    if !self.expression_compatible(initializer, &init_type, &declared) {
                        self.record_interface_compatibility_error(
                            &init_type, &declared, &stmt.span,
                        );
                        self.env.record_error(CheckerError::TypeMismatchContext {
                            context: TypeContext::VarInit,
                            expected: declared.clone(),
                            got: init_type.clone(),
                            span: stmt.span.clone(),
                        });
                    }
                    declared
                } else {
                    init_type
                };

                let sym_id = self.env.define(Symbol {
                    id: SymbolId(0),
                    name: name.clone(),
                    ty: final_type.clone(),
                    mutable: false,
                    kind: SymbolKind::Variable,
                });
                if let Some(source) = channel_alias_source {
                    if final_type.contains_unresolved_mutable_storage() {
                        self.register_unresolved_channel_alias(sym_id, source);
                    }
                }
                self.record_decl(
                    sym_id,
                    name,
                    final_type,
                    crate::sema::SymbolKind::Constant,
                    stmt.id,
                );
            }

            StatementKind::FnDecl {
                name,
                type_params,
                params,
                return_type,
                body,
                ..
            } => {
                if self.block_depth > 0 {
                    self.env.error(
                        &stmt.span,
                        format!(
                            "Nested function '{}' cannot be declared inside a block; use a closure instead",
                            name
                        ),
                    );
                    return;
                }
                // Function signature already registered in register_function_signature pass
                // Here we just check the function body

                // Set current type params for generic functions
                let mut type_param_scope = self.current_type_params.clone();
                type_param_scope.extend(
                    type_params
                        .iter()
                        .map(|tp| (tp.name.clone(), tp.bounds.clone())),
                );
                let old_type_params =
                    core::mem::replace(&mut self.current_type_params, type_param_scope);

                let param_types: Vec<_> = params
                    .iter()
                    .map(|p| self.resolve_type_expr(&p.type_ann))
                    .collect();

                // Check default parameter values have correct types
                for (param, param_type) in params.iter().zip(param_types.iter()) {
                    if let Some(default_expr) = &param.default {
                        let default_type = self.check_expression(default_expr);
                        if !self.types_compatible(&default_type, param_type) {
                            self.env.record_error(CheckerError::TypeMismatchContext {
                                context: TypeContext::DefaultValue {
                                    param: param.name.clone(),
                                },
                                expected: param_type.clone(),
                                got: default_type,
                                span: param.span.clone(),
                            });
                        }
                    }
                }

                let ret_type = return_type
                    .as_ref()
                    .map(|t| self.resolve_type_expr(t))
                    .unwrap_or(Type::Any);

                // Check function body
                self.env.push_scope();

                // Add parameters to scope
                for (param, param_type) in params.iter().zip(param_types.iter()) {
                    let sym_id = self.env.define(Symbol {
                        id: SymbolId(0),
                        name: param.name.clone(),
                        ty: param_type.clone(),
                        mutable: false,
                        kind: SymbolKind::Parameter,
                    });
                    self.record_decl(
                        sym_id,
                        &param.name,
                        param_type.clone(),
                        crate::sema::SymbolKind::Parameter,
                        param.id,
                    );
                }

                let prev_return = self.current_function_return_type.take();
                self.current_function_return_type = Some(ret_type);

                self.check_block(body);

                self.current_function_return_type = prev_return;
                self.env.pop_scope();

                // Restore old type params
                self.current_type_params = old_type_params;
            }

            StatementKind::ExternFn { name, params, .. } => {
                if self.block_depth > 0 {
                    self.env.error(
                        &stmt.span,
                        format!("Extern function '{}' must be declared at top level", name),
                    );
                    return;
                }

                let param_types: Vec<_> = params
                    .iter()
                    .map(|p| self.resolve_type_expr(&p.type_ann))
                    .collect();

                for (param, param_type) in params.iter().zip(param_types.iter()) {
                    if let Some(default_expr) = &param.default {
                        let default_type = self.check_expression(default_expr);
                        if !self.types_compatible(&default_type, param_type) {
                            self.env.record_error(CheckerError::TypeMismatchContext {
                                context: TypeContext::DefaultValue {
                                    param: param.name.clone(),
                                },
                                expected: param_type.clone(),
                                got: default_type,
                                span: param.span.clone(),
                            });
                        }
                    }
                }

                self.env.push_scope();
                for (param, param_type) in params.iter().zip(param_types.iter()) {
                    let sym_id = self.env.define(Symbol {
                        id: SymbolId(0),
                        name: param.name.clone(),
                        ty: param_type.clone(),
                        mutable: false,
                        kind: SymbolKind::Parameter,
                    });
                    self.record_decl(
                        sym_id,
                        &param.name,
                        param_type.clone(),
                        crate::sema::SymbolKind::Parameter,
                        param.id,
                    );
                }
                self.env.pop_scope();
            }

            StatementKind::Expression(expr) => {
                self.check_expression(expr);
            }

            StatementKind::Return(value) => {
                let return_type = value
                    .as_ref()
                    .map(|e| self.check_expression(e))
                    .unwrap_or(Type::Void);

                if let Some(expected) = self.current_function_return_type.clone() {
                    let compatible = value.as_ref().is_some_and(|expression| {
                        self.expression_compatible(expression, &return_type, &expected)
                    }) || (value.is_none()
                        && self.types_compatible(&return_type, &expected));
                    if !compatible {
                        self.record_interface_compatibility_error(
                            &return_type,
                            &expected,
                            &stmt.span,
                        );
                        self.env.record_error(CheckerError::TypeMismatchContext {
                            context: TypeContext::Return,
                            expected,
                            got: return_type,
                            span: stmt.span.clone(),
                        });
                    }
                }
            }

            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond_type = self.check_expression(condition);
                if cond_type != Type::Bool && cond_type != Type::Unknown {
                    self.env.record_error(CheckerError::ConditionMustBeBool {
                        got: Some(cond_type),
                        span: stmt.span.clone(),
                    });
                }

                self.env.push_scope();
                self.check_block(then_branch);
                self.env.pop_scope();

                if let Some(else_block) = else_branch {
                    self.env.push_scope();
                    self.check_block(else_block);
                    self.env.pop_scope();
                }
            }

            StatementKind::While { condition, body } => {
                let cond_type = self.check_expression(condition);
                if cond_type != Type::Bool && cond_type != Type::Unknown {
                    self.env.record_error(CheckerError::ConditionMustBeBool {
                        got: Some(cond_type),
                        span: stmt.span.clone(),
                    });
                }

                let prev_in_loop = self.in_loop;
                self.in_loop = true;
                self.env.push_scope();
                self.check_block(body);
                self.env.pop_scope();
                self.in_loop = prev_in_loop;
            }

            StatementKind::For {
                variable,
                iterable,
                body,
            } => {
                let iter_type = self.check_expression(iterable);

                // Infer element type from iterable
                let elem_type = match &iter_type {
                    Type::Array(elem) => *elem.clone(),
                    Type::String => Type::Char,
                    Type::Tuple(elements) => {
                        // A homogeneous tuple has one statically known slot
                        // representation. Heterogeneous tuples cross the
                        // loop binder as `any`, so codegen can decode each
                        // slot from the tuple descriptor rather than guessing
                        // one element type for all positions.
                        match elements.first() {
                            None => Type::Any,
                            Some(first) if elements.iter().all(|element| element == first) => {
                                first.clone()
                            }
                            Some(_) => Type::Any,
                        }
                    }
                    ty if ty.is_builtin_range() => Type::Int,
                    Type::Any | Type::Unknown => Type::Any,
                    _ => {
                        self.env.error(
                            &iterable.span,
                            format!(
                                "Cannot iterate value of type '{}'; expected an array, string, tuple, or range",
                                iter_type.display_name()
                            ),
                        );
                        // Keep checking the body after reporting the concrete
                        // non-iterable so error-tolerant analysis can recover.
                        Type::Any
                    }
                };

                let prev_in_loop = self.in_loop;
                self.in_loop = true;
                self.env.push_scope();

                let sym_id = self.env.define(Symbol {
                    id: SymbolId(0),
                    name: variable.clone(),
                    ty: elem_type.clone(),
                    mutable: false,
                    kind: SymbolKind::Variable,
                });
                self.record_decl(
                    sym_id,
                    variable,
                    elem_type,
                    crate::sema::SymbolKind::Variable,
                    stmt.id,
                );

                self.check_block(body);
                self.env.pop_scope();
                self.in_loop = prev_in_loop;
            }

            StatementKind::Loop { body } => {
                let prev_in_loop = self.in_loop;
                self.in_loop = true;
                self.env.push_scope();
                self.check_block(body);
                self.env.pop_scope();
                self.in_loop = prev_in_loop;
            }

            StatementKind::Break(value) => {
                if let Some(value) = value {
                    self.check_expression(value);
                }
                if !self.in_loop {
                    self.env.record_error(CheckerError::BreakOutsideLoop {
                        span: stmt.span.clone(),
                    });
                }
            }

            StatementKind::Continue => {
                if !self.in_loop {
                    self.env.record_error(CheckerError::ContinueOutsideLoop {
                        span: stmt.span.clone(),
                    });
                }
            }

            StatementKind::Block(block) => {
                self.env.push_scope();
                self.check_block(block);
                self.env.pop_scope();
            }

            StatementKind::Import { .. } => {
                // Import handling would go here
            }

            StatementKind::ImplDecl { type_name, .. } => {
                if self.block_depth > 0 {
                    self.env.error(
                        &stmt.span,
                        format!(
                            "Impl block for '{}' is only allowed at top level",
                            type_name
                        ),
                    );
                }
            }
            // Type declarations are handled in collect_type_def
            StatementKind::ClassDecl { .. }
            | StatementKind::StructDecl { .. }
            | StatementKind::EnumDecl { .. }
            | StatementKind::InterfaceDecl { .. }
            | StatementKind::TypeAlias { .. }
            | StatementKind::Use { .. }
            | StatementKind::TraitDecl { .. } => {}
        }
    }

    pub(super) fn check_block(&mut self, block: &Block) {
        self.block_depth += 1;
        for stmt in &block.statements {
            self.check_statement(stmt);
        }
        self.block_depth -= 1;
    }

    /// Record [`FieldResolution`](crate::sema::FieldResolution) entries for
    /// `self.member` accesses inside the bodies of `impl`/`struct`/`class`
    /// methods.
    ///
    /// Inline method checking resolves ordinary expressions, but it does not
    /// attach the owner/member relationship needed by LSP find-references and
    /// rename. This pass walks method bodies *purely to record* that link; it
    /// emits no diagnostics and changes no types.
    pub(super) fn record_self_members(&mut self, stmt: &Statement) {
        let (type_name, methods) = match &stmt.kind {
            StatementKind::ImplDecl {
                type_name, methods, ..
            } => (type_name.as_str(), methods),
            StatementKind::StructDecl { name, methods, .. }
            | StatementKind::ClassDecl { name, methods, .. } => (name.as_str(), methods),
            _ => return,
        };

        let self_type = self.owner_type(type_name);

        for method in methods {
            if let StatementKind::FnDecl { body, .. } = &method.kind {
                self.record_self_members_in_block(body, &self_type);
            }
        }
    }

    pub(super) fn record_self_members_in_block(&mut self, block: &Block, self_type: &Type) {
        for stmt in &block.statements {
            self.record_self_members_in_stmt(stmt, self_type);
        }
    }

    pub(super) fn record_self_members_in_stmt(&mut self, stmt: &Statement, self_type: &Type) {
        match &stmt.kind {
            StatementKind::VarDecl {
                initializer: Some(init),
                ..
            } => {
                self.record_self_members_in_expr(init, self_type);
            }
            StatementKind::ConstDecl { initializer, .. } => {
                self.record_self_members_in_expr(initializer, self_type);
            }
            StatementKind::Expression(e) => self.record_self_members_in_expr(e, self_type),
            StatementKind::Return(Some(e)) | StatementKind::Break(Some(e)) => {
                self.record_self_members_in_expr(e, self_type)
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.record_self_members_in_expr(condition, self_type);
                self.record_self_members_in_block(then_branch, self_type);
                if let Some(b) = else_branch {
                    self.record_self_members_in_block(b, self_type);
                }
            }
            StatementKind::While { condition, body } => {
                self.record_self_members_in_expr(condition, self_type);
                self.record_self_members_in_block(body, self_type);
            }
            StatementKind::For { iterable, body, .. } => {
                self.record_self_members_in_expr(iterable, self_type);
                self.record_self_members_in_block(body, self_type);
            }
            StatementKind::Loop { body } => self.record_self_members_in_block(body, self_type),
            StatementKind::Block(b) => self.record_self_members_in_block(b, self_type),
            _ => {}
        }
    }

    pub(super) fn record_self_members_in_expr(&mut self, expr: &Expression, self_type: &Type) {
        // Record a resolution when the receiver is the `self` identifier.
        if let ExpressionKind::FieldAccess { object, field } = &expr.kind {
            if matches!(&object.kind, ExpressionKind::Identifier(n) if n == "self")
                && !self.sema.field_resolution.contains_key(&expr.id)
            {
                let resolved_type = self
                    .member_type_on(self_type, field)
                    .unwrap_or(Type::Unknown);
                self.sema.field_resolution.insert(
                    expr.id,
                    crate::sema::FieldResolution {
                        owner_type: self_type.clone(),
                        field_name: field.clone(),
                        is_method: matches!(&resolved_type, Type::Function { .. }),
                        resolved_type,
                    },
                );
            }
        }

        // Recurse into sub-expressions (mirrors the structure used elsewhere).
        match &expr.kind {
            ExpressionKind::Binary { left, right, .. } => {
                self.record_self_members_in_expr(left, self_type);
                self.record_self_members_in_expr(right, self_type);
            }
            ExpressionKind::Unary { operand, .. } => {
                self.record_self_members_in_expr(operand, self_type)
            }
            ExpressionKind::Call { callee, args, .. } => {
                self.record_self_members_in_expr(callee, self_type);
                for a in args {
                    self.record_self_members_in_expr(&a.value, self_type);
                }
            }
            ExpressionKind::MethodCall { receiver, args, .. } => {
                self.record_self_members_in_expr(receiver, self_type);
                for a in args {
                    self.record_self_members_in_expr(&a.value, self_type);
                }
            }
            ExpressionKind::FieldAccess { object, .. }
            | ExpressionKind::OptionalAccess { object, .. } => {
                self.record_self_members_in_expr(object, self_type)
            }
            ExpressionKind::Index { object, index } => {
                self.record_self_members_in_expr(object, self_type);
                self.record_self_members_in_expr(index, self_type);
            }
            ExpressionKind::Array(items) | ExpressionKind::Tuple(items) => {
                for e in items {
                    self.record_self_members_in_expr(e, self_type);
                }
            }
            ExpressionKind::Map(pairs) => {
                for (k, v) in pairs {
                    self.record_self_members_in_expr(k, self_type);
                    self.record_self_members_in_expr(v, self_type);
                }
            }
            ExpressionKind::StructLiteral { fields, .. } => {
                for (_, e) in fields {
                    self.record_self_members_in_expr(e, self_type);
                }
            }
            ExpressionKind::Lambda { body, .. } => {
                self.record_self_members_in_expr(body, self_type)
            }
            ExpressionKind::IfExpr {
                condition,
                then_expr,
                else_expr,
            } => {
                self.record_self_members_in_expr(condition, self_type);
                self.record_self_members_in_expr(then_expr, self_type);
                self.record_self_members_in_expr(else_expr, self_type);
            }
            ExpressionKind::Match { subject, arms } => {
                self.record_self_members_in_expr(subject, self_type);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.record_self_members_in_expr(g, self_type);
                    }
                    self.record_self_members_in_expr(&arm.body, self_type);
                }
            }
            ExpressionKind::Range { start, end, .. } => {
                if let Some(s) = start {
                    self.record_self_members_in_expr(s, self_type);
                }
                if let Some(e) = end {
                    self.record_self_members_in_expr(e, self_type);
                }
            }
            ExpressionKind::Cast { expr, .. } | ExpressionKind::TypeCheck { expr, .. } => {
                self.record_self_members_in_expr(expr, self_type)
            }
            ExpressionKind::Assign { target, value }
            | ExpressionKind::CompoundAssign { target, value, .. } => {
                self.record_self_members_in_expr(target, self_type);
                self.record_self_members_in_expr(value, self_type);
            }
            ExpressionKind::Block(b) => self.record_self_members_in_block(b, self_type),
            ExpressionKind::Spawn(e) | ExpressionKind::Try(e) => {
                self.record_self_members_in_expr(e, self_type)
            }
            _ => {}
        }
    }
}

//! Pattern exhaustiveness helpers, constructor/struct pattern typing, and destructuring bindings.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::{Symbol, SymbolKind, Type, TypeChecker, TypeDef, TypeDefKind};
use crate::ast::*;
use crate::collections::{HashMap, HashSet};
use crate::ids::{NodeId, SymbolId};

#[derive(Clone)]
struct PatternBindingInfo {
    name: String,
    ty: Type,
    pattern_id: NodeId,
}

type StructPatternFields = (String, Vec<(String, Type, bool)>);

impl TypeChecker {
    /// Whether a pattern unconditionally matches any value (wildcard `_`, a bare
    /// variable binding, or an `@`-binding wrapping a catch-all).
    pub(super) fn pattern_is_catch_all(pattern: &Pattern) -> bool {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Variable(_) => true,
            PatternKind::Binding { pattern, .. } => Self::pattern_is_catch_all(pattern),
            PatternKind::Or(patterns) => patterns.iter().any(Self::pattern_is_catch_all),
            _ => false,
        }
    }

    /// Record which enum variants of `enum_name` a pattern covers unconditionally.
    /// Constructor patterns may be qualified (`Color::Red`) or bare (`Red`), and only
    /// mark their variant covered when every sub-pattern is a catch-all so refutable
    /// sub-patterns (e.g. `Some(0)` or `Pair(x, 0 | 1)`) do not claim full coverage.
    pub(super) fn collect_covered_variants(
        pattern: &Pattern,
        enum_name: &str,
        covered: &mut HashSet<String>,
    ) {
        match &pattern.kind {
            PatternKind::Constructor { name, fields } => {
                if fields.iter().all(Self::pattern_is_catch_all) {
                    let variant = name
                        .strip_prefix(&format!("{}::", enum_name))
                        .unwrap_or(name);
                    covered.insert(variant.to_string());
                }
            }
            PatternKind::Binding { pattern, .. } => {
                Self::collect_covered_variants(pattern, enum_name, covered);
            }
            PatternKind::Or(patterns) => {
                for p in patterns {
                    Self::collect_covered_variants(p, enum_name, covered);
                }
            }
            _ => {}
        }
    }

    fn merge_pattern_bindings(
        &mut self,
        into: &mut Vec<PatternBindingInfo>,
        bindings: Vec<PatternBindingInfo>,
        span: &Span,
    ) {
        for binding in bindings {
            if into.iter().any(|existing| existing.name == binding.name) {
                self.env.error(
                    span,
                    format!("Pattern binds '{}' more than once", binding.name),
                );
            } else {
                into.push(binding);
            }
        }
    }

    pub(super) fn generic_owner_bindings(
        &self,
        subject_type: &Type,
    ) -> (String, HashMap<String, Type>) {
        if let Some(instance) = self.generic_type_instance(subject_type) {
            let base_name = instance.base_name.clone();
            let params = self.env.generic_type_params(&base_name).unwrap_or_default();
            let bindings = params
                .iter()
                .cloned()
                .zip(instance.args.iter().cloned())
                .collect();
            return (base_name, bindings);
        }
        let name = match subject_type {
            Type::Struct(name) | Type::Class(name) | Type::Enum(name) => name.clone(),
            _ => String::new(),
        };
        (name, HashMap::new())
    }

    pub(super) fn constructor_pattern_field_types(
        &mut self,
        name: &str,
        subject_type: &Type,
        span: &Span,
    ) -> Option<Vec<Type>> {
        let variant = name.rsplit("::").next().unwrap_or(name);
        match subject_type {
            Type::Optional(inner) if variant == "Some" => return Some(vec![(**inner).clone()]),
            Type::Optional(_) if variant == "None" => return Some(Vec::new()),
            Type::Optional(inner) => {
                return self.constructor_pattern_field_types(name, inner, span)
            }
            Type::Result { ok_type, .. } if variant == "Ok" => {
                return Some(vec![(**ok_type).clone()])
            }
            Type::Result { err_type, .. } if variant == "Err" => {
                return Some(vec![(**err_type).clone()])
            }
            _ => {}
        }

        let (enum_name, bindings) = self.generic_owner_bindings(subject_type);
        if enum_name.is_empty() {
            self.env.error(
                span,
                format!(
                    "Constructor pattern '{}' cannot match '{}'",
                    name,
                    subject_type.display_name()
                ),
            );
            return None;
        }
        if let Some((qualifier, _)) = name.rsplit_once("::") {
            if qualifier != enum_name {
                self.env.error(
                    span,
                    format!(
                        "Constructor '{}' does not belong to enum '{}'",
                        name, enum_name
                    ),
                );
            }
        }
        let variants = match self.env.lookup_type(&enum_name).cloned() {
            Some(TypeDef {
                kind: TypeDefKind::Enum { variants },
                ..
            }) => variants,
            _ => {
                self.env
                    .error(span, format!("Unknown enum '{}' in pattern", enum_name));
                return None;
            }
        };
        let Some((_, fields)) = variants
            .into_iter()
            .find(|(candidate, _)| candidate == variant)
        else {
            self.env.error(
                span,
                format!("Enum '{}' has no variant '{}'", enum_name, variant),
            );
            return None;
        };
        Some(
            fields
                .iter()
                .map(|field| self.substitute_type(field, &bindings))
                .collect(),
        )
    }

    pub(super) fn struct_pattern_field_types(
        &mut self,
        pattern_name: &str,
        subject_type: &Type,
        span: &Span,
    ) -> Option<StructPatternFields> {
        let (subject_name, bindings) = self.generic_owner_bindings(subject_type);
        if subject_name.is_empty() {
            self.env.error(
                span,
                format!(
                    "Struct pattern cannot match '{}'",
                    subject_type.display_name()
                ),
            );
            return None;
        }
        let owner = if pattern_name.is_empty() {
            subject_name.clone()
        } else {
            pattern_name.to_string()
        };
        if owner != subject_name {
            self.env.error(
                span,
                format!(
                    "Struct pattern '{}' cannot match '{}'",
                    owner,
                    subject_type.display_name()
                ),
            );
            return None;
        }
        let fields = match self.env.lookup_type(&owner).cloned() {
            Some(TypeDef {
                kind: TypeDefKind::Struct { fields, .. },
                ..
            }) => fields,
            Some(TypeDef {
                kind: TypeDefKind::Class { .. },
                ..
            }) => self.env.get_class_fields(&owner),
            _ => {
                self.env
                    .error(span, format!("Unknown struct '{}' in pattern", owner));
                return None;
            }
        };
        Some((
            owner,
            fields
                .into_iter()
                .map(|(name, ty, public)| (name, self.substitute_type(&ty, &bindings), public))
                .collect(),
        ))
    }

    fn pattern_bindings(
        &mut self,
        pattern: &Pattern,
        subject_type: &Type,
    ) -> Vec<PatternBindingInfo> {
        self.sema
            .pattern_types
            .insert(pattern.id, subject_type.clone());
        match &pattern.kind {
            PatternKind::Variable(name) => vec![PatternBindingInfo {
                name: name.clone(),
                ty: subject_type.clone(),
                pattern_id: pattern.id,
            }],
            PatternKind::Wildcard => Vec::new(),
            PatternKind::Literal(expression) => {
                let literal_type = self.check_expression(expression);
                if !self.types_compatible(&literal_type, subject_type) {
                    self.env.error(
                        &pattern.span,
                        format!(
                            "Pattern of type '{}' cannot match '{}'",
                            literal_type.display_name(),
                            subject_type.display_name()
                        ),
                    );
                }
                Vec::new()
            }
            PatternKind::Binding {
                name,
                pattern: inner,
            } => {
                let mut bindings = vec![PatternBindingInfo {
                    name: name.clone(),
                    ty: subject_type.clone(),
                    pattern_id: pattern.id,
                }];
                let inner_bindings = self.pattern_bindings(inner, subject_type);
                self.merge_pattern_bindings(&mut bindings, inner_bindings, &inner.span);
                bindings
            }
            PatternKind::Tuple(patterns) => {
                let Type::Tuple(types) = subject_type else {
                    self.env.error(
                        &pattern.span,
                        format!(
                            "Tuple pattern cannot match '{}'",
                            subject_type.display_name()
                        ),
                    );
                    return Vec::new();
                };
                if patterns.len() != types.len() {
                    self.env.error(
                        &pattern.span,
                        format!(
                            "Tuple pattern has {} elements, but the value has {}",
                            patterns.len(),
                            types.len()
                        ),
                    );
                }
                let mut bindings = Vec::new();
                for (sub_pattern, element_type) in patterns.iter().zip(types) {
                    let nested = self.pattern_bindings(sub_pattern, element_type);
                    self.merge_pattern_bindings(&mut bindings, nested, &sub_pattern.span);
                }
                bindings
            }
            PatternKind::Constructor { name, fields } => {
                let Some(field_types) =
                    self.constructor_pattern_field_types(name, subject_type, &pattern.span)
                else {
                    return Vec::new();
                };
                if fields.len() != field_types.len() {
                    self.env.error(
                        &pattern.span,
                        format!(
                            "Constructor '{}' expects {} field{}, got {}",
                            name,
                            field_types.len(),
                            if field_types.len() == 1 { "" } else { "s" },
                            fields.len()
                        ),
                    );
                }
                let mut bindings = Vec::new();
                for (sub_pattern, field_type) in fields.iter().zip(field_types.iter()) {
                    let nested = self.pattern_bindings(sub_pattern, field_type);
                    self.merge_pattern_bindings(&mut bindings, nested, &sub_pattern.span);
                }
                bindings
            }
            PatternKind::Struct {
                name,
                fields: pattern_fields,
                ..
            } => {
                let Some((owner, fields)) =
                    self.struct_pattern_field_types(name, subject_type, &pattern.span)
                else {
                    return Vec::new();
                };
                let mut bindings = Vec::new();
                for (field_name, sub_pattern) in pattern_fields {
                    let Some((_, field_type, _)) = fields
                        .iter()
                        .find(|(candidate, _, _)| candidate == field_name)
                    else {
                        self.env.error(
                            &sub_pattern.span,
                            format!("Struct '{}' has no field '{}'", owner, field_name),
                        );
                        continue;
                    };
                    let nested = self.pattern_bindings(sub_pattern, field_type);
                    self.merge_pattern_bindings(&mut bindings, nested, &sub_pattern.span);
                }
                bindings
            }
            PatternKind::Or(alternatives) => {
                let Some(first) = alternatives.first() else {
                    self.env
                        .error(&pattern.span, "Or-pattern has no alternatives".to_string());
                    return Vec::new();
                };
                let canonical = self.pattern_bindings(first, subject_type);
                let canonical_types: HashMap<&str, &Type> = canonical
                    .iter()
                    .map(|binding| (binding.name.as_str(), &binding.ty))
                    .collect();
                for alternative in &alternatives[1..] {
                    let bindings = self.pattern_bindings(alternative, subject_type);
                    let alternative_types: HashMap<&str, &Type> = bindings
                        .iter()
                        .map(|binding| (binding.name.as_str(), &binding.ty))
                        .collect();
                    let mut expected_names = canonical_types.keys().copied().collect::<Vec<_>>();
                    let mut actual_names = alternative_types.keys().copied().collect::<Vec<_>>();
                    expected_names.sort_unstable();
                    actual_names.sort_unstable();
                    if expected_names != actual_names {
                        self.env.error(
                            &alternative.span,
                            format!(
                                "All alternatives in an or-pattern must bind the same variables; expected [{}], found [{}]",
                                expected_names.join(", "),
                                actual_names.join(", ")
                            ),
                        );
                        continue;
                    }
                    for name in expected_names {
                        if canonical_types[name] != alternative_types[name] {
                            self.env.error(
                                &alternative.span,
                                format!(
                                    "Binding '{}' has incompatible types '{}' and '{}' across or-pattern alternatives",
                                    name,
                                    canonical_types[name].display_name(),
                                    alternative_types[name].display_name()
                                ),
                            );
                        }
                    }
                }
                drop(canonical_types);
                canonical
            }
            PatternKind::Range { start, end, .. } => {
                self.pattern_bindings(start, subject_type);
                self.pattern_bindings(end, subject_type);
                Vec::new()
            }
        }
    }

    pub(super) fn bind_pattern_variables(&mut self, pattern: &Pattern, subject_type: &Type) {
        for binding in self.pattern_bindings(pattern, subject_type) {
            let sym_id = self.env.define(Symbol {
                id: SymbolId(0),
                name: binding.name.clone(),
                ty: binding.ty.clone(),
                mutable: false,
                kind: SymbolKind::Variable,
            });
            self.record_decl(
                sym_id,
                &binding.name,
                binding.ty,
                crate::sema::SymbolKind::Variable,
                binding.pattern_id,
            );
        }
    }

    /// Bind destructuring pattern variables for let/var declarations
    pub(super) fn bind_destructuring_pattern(
        &mut self,
        pattern: &Pattern,
        subject_type: &Type,
        mutable: bool,
        span: &Span,
    ) {
        match &pattern.kind {
            PatternKind::Variable(name) => {
                let sym_id = self.env.define(Symbol {
                    id: SymbolId(0),
                    name: name.clone(),
                    ty: subject_type.clone(),
                    mutable,
                    kind: SymbolKind::Variable,
                });
                self.record_decl(
                    sym_id,
                    name,
                    subject_type.clone(),
                    crate::sema::SymbolKind::Variable,
                    pattern.id,
                );
            }
            PatternKind::Wildcard => {
                // Wildcard doesn't bind any variables
            }
            PatternKind::Tuple(patterns) => {
                // For tuple patterns, each element binds to the corresponding tuple/array element type
                match subject_type {
                    Type::Tuple(types) => {
                        if patterns.len() != types.len() {
                            self.env.error(
                                span,
                                format!(
                                    "Tuple pattern has {} elements but value has {}",
                                    patterns.len(),
                                    types.len()
                                ),
                            );
                            return;
                        }
                        for (pat, ty) in patterns.iter().zip(types.iter()) {
                            self.bind_destructuring_pattern(pat, ty, mutable, span);
                        }
                    }
                    Type::Array(elem_type) => {
                        // Allow destructuring arrays as tuples
                        for pat in patterns {
                            self.bind_destructuring_pattern(pat, elem_type, mutable, span);
                        }
                    }
                    _ => {
                        self.env.error(
                            span,
                            format!(
                                "Cannot destructure type '{}' with tuple pattern",
                                subject_type.display_name()
                            ),
                        );
                    }
                }
            }
            PatternKind::Struct {
                fields: pattern_fields,
                ..
            } => {
                // For struct patterns, look up field types from the struct definition
                if let Type::Struct(struct_name) = subject_type {
                    // Clone the struct fields to avoid borrow issues
                    let struct_fields_opt = self.env.lookup_type(struct_name).and_then(|td| {
                        if let TypeDefKind::Struct { fields, .. } = &td.kind {
                            Some(fields.clone())
                        } else {
                            None
                        }
                    });

                    if let Some(struct_fields) = struct_fields_opt {
                        for (field_name, field_pattern) in pattern_fields {
                            if let Some((_, field_type, _)) =
                                struct_fields.iter().find(|(n, _, _)| n == field_name)
                            {
                                self.bind_destructuring_pattern(
                                    field_pattern,
                                    field_type,
                                    mutable,
                                    span,
                                );
                            } else {
                                self.env.error(
                                    span,
                                    format!(
                                        "Unknown field '{}' in struct '{}'",
                                        field_name, struct_name
                                    ),
                                );
                            }
                        }
                    }
                } else {
                    self.env.error(
                        span,
                        format!(
                            "Cannot destructure type '{}' with struct pattern",
                            subject_type.display_name()
                        ),
                    );
                }
            }
            _ => {
                self.env
                    .error(span, "Unsupported pattern in destructuring".to_string());
            }
        }
    }
}

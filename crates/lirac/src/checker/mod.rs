//! Lira Type Checker
//!
//! Validates types and performs type inference.
//! See docs/lira/02-type-system.md for the full specification.

mod env;
mod expr;
mod generics;
mod patterns;
mod stmt;
mod suggest;
mod types;

#[cfg(test)]
mod tests;

pub use env::{ImplMethod, Symbol, SymbolKind, TypeDef, TypeDefKind, TypeEnv};
pub use generics::GenericInstantiation;
pub use types::{Type, BUILTIN_RANGE_TYPE};

use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::Program;
use crate::collections::{HashMap, HashSet};
use crate::errors::CheckerError;
use crate::ids::SymbolId;
use crate::sema::SemanticTables;

/// The type checker
pub struct TypeChecker {
    env: TypeEnv,
    current_function_return_type: Option<Type>,
    in_loop: bool,
    block_depth: usize,
    current_type_name: Option<String>, // For resolving Self type in struct/class methods
    /// Current generic type parameters with their bounds (e.g., T -> [Eq, Hash])
    current_type_params: HashMap<String, Vec<String>>,
    /// All instantiations of generic functions discovered during type checking.
    ///
    /// UNUSED INFRA: populated as a side effect of checking generic calls but
    /// never read by codegen (generics are type-erased, not monomorphized).
    /// Retained as scaffolding for a future monomorphizing backend and asserted
    /// on by unit tests. See [`GenericInstantiation`].
    pub generic_instantiations: HashSet<GenericInstantiation>,
    /// Semantic tables being built during checking
    pub sema: SemanticTables,
    /// Canonical source binding for aliases of an unresolved `chan()` result.
    ///
    /// Unlike arrays, channels may safely share their deferred element
    /// inference: every alias denotes the same send/receive endpoint.  Keeping
    /// this relation by stable symbol id ensures the first concrete send (or
    /// parameter flow) refines the entire alias group rather than only the
    /// spelling used at that call site.
    channel_alias_roots: HashMap<SymbolId, SymbolId>,
    /// Top-level `fn` names registered during signature collection (for
    /// detecting conflicts with `extern fn` declarations).
    declared_functions: HashSet<String>,
    /// Top-level `extern fn` names registered during signature collection (for
    /// detecting duplicate or conflicting declarations).
    declared_extern_fns: HashSet<String>,
}

impl TypeChecker {
    pub fn new() -> Self {
        Self {
            env: TypeEnv::new(),
            current_function_return_type: None,
            current_type_name: None,
            in_loop: false,
            block_depth: 0,
            current_type_params: HashMap::new(),
            generic_instantiations: HashSet::new(),
            sema: SemanticTables::new(),
            channel_alias_roots: HashMap::new(),
            declared_functions: HashSet::new(),
            declared_extern_fns: HashSet::new(),
        }
    }

    pub fn check_program(&mut self, program: &Program) -> Result<CheckedProgram, String> {
        // First pass: register type names (for forward references)
        for stmt in &program.statements {
            self.register_type_name(stmt);
        }

        // Second pass: collect full type definitions
        for stmt in &program.statements {
            self.collect_type_def(stmt);
        }

        self.validate_class_inheritance_cycles(program);
        self.collect_reactive_classes(program);
        self.validate_class_fields(program);

        // Validate overrides after every class signature has been collected,
        // including classes declared later in the source file.
        self.validate_class_overrides(program);

        // Third pass: collect trait definitions and impl blocks
        for stmt in &program.statements {
            self.collect_impl_block(stmt);
        }

        // Interface satisfaction depends on the complete method set, including
        // methods collected from impl blocks and inherited class methods.
        self.validate_class_interfaces(program);

        // Fourth pass: register function signatures (for forward references / mutual recursion)
        for stmt in &program.statements {
            self.register_function_signature(stmt);
        }

        // Fifth pass: check all statements
        for stmt in &program.statements {
            self.check_statement(stmt);
        }

        // Sixth pass: check bodies nested in type declarations. They are not
        // ordinary top-level statements, so the main pass above deliberately
        // does not descend into them.
        for stmt in &program.statements {
            self.check_declared_method_bodies(stmt);
        }

        // Seventh pass: record `self.member` resolutions inside method bodies.
        for stmt in &program.statements {
            self.record_self_members(stmt);
        }

        // Keep resolved interface signatures available to downstream tools and
        // codegen even when checking succeeds.  The collecting path below does
        // the same snapshot for error-tolerant analysis.
        self.sema.type_members = self.env.collect_type_members();
        self.sema.interface_implementations = self.collect_runtime_interface_implementations();

        if self.env.has_errors() {
            let all_errors: Vec<String> = self
                .env
                .get_structured_errors()
                .iter()
                .map(|err| err.message())
                .collect();
            Err(all_errors.join("\n"))
        } else {
            // UNUSED INFRA: mirror the discovered instantiations into the
            // semantic tables. Codegen never reads `sema.generic_instantiations`
            // because generics are type-erased rather than monomorphized; this
            // copy exists only so the scaffolding stays consistent for a possible
            // future monomorphizing backend. (`concrete_type` is intentionally
            // left as `Unknown` — no consumer needs it.)
            for inst in &self.generic_instantiations {
                self.sema
                    .generic_instantiations
                    .push(crate::sema::GenericInstantiation {
                        generic_name: inst.function_name.clone(),
                        concrete_type: Type::Unknown,
                    });
            }
            Ok(CheckedProgram {
                program: program.clone(),
                sema: self.sema.clone(),
            })
        }
    }

    /// Run the full checking pipeline but ALWAYS return the checked program
    /// (best-effort AST + semantic tables) alongside any structured errors,
    /// rather than discarding the semantic tables when an error occurs.
    ///
    /// The semantic tables are populated during checking regardless of whether
    /// errors were found, which is exactly what error-tolerant tooling (the LSP)
    /// needs to offer hover/completion in a buffer that is mid-edit.
    pub fn check_program_collecting(
        &mut self,
        program: &Program,
    ) -> (CheckedProgram, Vec<CheckerError>) {
        // First pass: register type names (for forward references)
        for stmt in &program.statements {
            self.register_type_name(stmt);
        }

        // Second pass: collect full type definitions
        for stmt in &program.statements {
            self.collect_type_def(stmt);
        }

        self.validate_class_inheritance_cycles(program);
        self.collect_reactive_classes(program);
        self.validate_class_fields(program);

        // Validate overrides after every class signature has been collected,
        // including classes declared later in the source file.
        self.validate_class_overrides(program);

        // Third pass: collect trait definitions and impl blocks
        for stmt in &program.statements {
            self.collect_impl_block(stmt);
        }

        self.validate_class_interfaces(program);

        // Fourth pass: register function signatures
        for stmt in &program.statements {
            self.register_function_signature(stmt);
        }

        // Fifth pass: check all statements
        for stmt in &program.statements {
            self.check_statement(stmt);
        }

        // Sixth pass: check bodies nested in type declarations.
        for stmt in &program.statements {
            self.check_declared_method_bodies(stmt);
        }

        // Seventh pass: record `self.member` resolutions inside method bodies.
        for stmt in &program.statements {
            self.record_self_members(stmt);
        }

        // Mirror generic instantiations (UNUSED INFRA, kept consistent).
        for inst in &self.generic_instantiations {
            self.sema
                .generic_instantiations
                .push(crate::sema::GenericInstantiation {
                    generic_name: inst.function_name.clone(),
                    concrete_type: Type::Unknown,
                });
        }

        // Snapshot type members so tooling can enumerate them after the checker
        // (and its TypeEnv) is dropped.
        self.sema.type_members = self.env.collect_type_members();
        self.sema.interface_implementations = self.collect_runtime_interface_implementations();

        let errors = self.env.get_structured_errors().to_vec();
        let checked = CheckedProgram {
            program: program.clone(),
            sema: self.sema.clone(),
        };
        (checked, errors)
    }
}

impl Default for TypeChecker {
    fn default() -> Self {
        Self::new()
    }
}

/// A type-checked program with semantic information
#[derive(Debug, Clone)]
pub struct CheckedProgram {
    pub program: Program,
    pub sema: SemanticTables,
}

/// Type check a program
pub fn check(program: &Program) -> Result<CheckedProgram, String> {
    let mut checker = TypeChecker::new();
    checker.check_program(program)
}

/// Type check a program, returning the checked program (when successful) along
/// with the structured errors collected during checking. Unlike [`check`], this
/// exposes the structured [`CheckerError`]s with their spans instead of
/// flattening them into a single string.
pub fn check_collecting(program: &Program) -> (Option<CheckedProgram>, Vec<CheckerError>) {
    let mut checker = TypeChecker::new();
    let (checked, errors) = checker.check_program_collecting(program);
    // Always return the checked program: the semantic tables are populated
    // (best-effort) even when errors were found, which error-tolerant tooling
    // relies on. Errors are reported separately.
    (Some(checked), errors)
}

//! Lowering checked Lira into Cranelift IR.
//!
//! The bytecode backend in `lirac::codegen` emits stack machine instructions
//! against a tagged `Value`. This backend walks the same AST but consults the
//! checker's `SemanticTables` at every expression, so it always knows the
//! concrete type it is dealing with and can emit unboxed machine operations:
//! `a + b` on two `int`s is one `iadd`, `pt.x` is one `load` at a constant
//! offset, and a `match` over an enum is a load of the discriminant followed by
//! a comparison chain.
//!
//! Anything the backend cannot lower yet is reported as
//! `CodegenError::Unsupported` rather than mis-compiled — the bytecode VM stays
//! the complete implementation of the language.

use std::collections::{HashMap, HashSet};

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    types, AbiParam, Block, FuncRef, InstBuilder, MemFlagsData, Signature, StackSlotData,
    StackSlotKind, Type as ClifType, Value,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};

use lirac::ast::{
    expand_or_pattern, Argument, BinaryOp, Block as AstBlock, Expression, ExpressionKind, MatchArm,
    Parameter, Pattern, PatternKind, Program, SelectArm, SelectArmKind, Span, Statement,
    StatementKind, UnaryOp,
};
use lirac::checker::Type;
use lirac::ids::NodeId;
use lirac::sema::SemanticTables;

use crate::abi::{
    extern_abi_type, extern_c_symbol_name, is_unsigned, optional_is_boxed, repr_of, Repr,
};
use crate::error::{CodegenError, CodegenResult};
use crate::layout::{
    self, mangle, sanitise_symbol, storage_size, substitute, LayoutMap, CLASS_VTABLE_OFFSET,
    CLOSURE_CAPTURES_OFFSET, CLOSURE_CODE_OFFSET, CLOSURE_COUNT_OFFSET, ENUM_PAYLOAD_OFFSET,
    ENUM_TAG_OFFSET, HEADER_SIZE, OPTIONAL_SLOT_OFFSET, SLOT_SIZE,
};
use crate::runtime;

mod aggregate;
mod any;
mod call;
mod closure;
mod concurrency;
mod expr;
mod generics;
mod infer;
mod interface;
mod pattern;
mod stmt;

use self::any::*;
use self::expr::*;
use self::generics::*;
use self::infer::*;
use self::interface::*;
use self::stmt::*;
/// Symbol of the generated fiber-0 entry point.
pub const ENTRY_SYMBOL: &str = "lira__entry";

pub(super) const REACTIVE_ALLOC_FN: &str = "__lira_reactive_alloc_id";
pub(super) const REACTIVE_TRACK_FN: &str = "__lira_reactive_track";
pub(super) const REACTIVE_NOTIFY_FN: &str = "__lira_reactive_notify";
pub(super) const REACTIVE_ID_FIELD: &str = "__reactive_id";

/// An `extern fn` symbol referenced by lowered machine code.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternFnRef {
    /// Lira-level function name (e.g. `"set_text"`).
    pub lira_name: String,
    /// Declared host symbol name (e.g. `"gui.set_text"`).
    pub host_name: String,
    /// Deterministic C-linkable symbol name (e.g. `"lira_host_gui_set_text"`).
    pub c_symbol: String,
    /// Source span of the `extern fn` declaration.
    pub span: Span,
}

#[derive(Clone)]
enum FnTarget {
    /// A Lira function or method defined in this module.
    Local(FuncId),
    /// An `extern fn` imported with C linkage. Declared lazily on first
    /// reference so unused declarations do not emit dangling undefined symbols.
    Extern {
        lira_name: String,
        host_name: String,
        c_symbol: String,
        span: Span,
        func_id: Option<FuncId>,
    },
}

/// A user function, method, or `extern fn`, resolved to its symbol and signature.
struct FnInfo {
    symbol: String,
    target: FnTarget,
    /// Declared parameters, `self` included when present.
    params: Vec<ParamInfo>,
    ret: Type,
    /// Set for methods, naming the type `self` belongs to.
    owner: Option<String>,
}

impl FnInfo {
    fn is_extern(&self) -> bool {
        matches!(self.target, FnTarget::Extern { .. })
    }

    fn local_func_id(&self) -> Option<FuncId> {
        match self.target {
            FnTarget::Local(id) => Some(id),
            FnTarget::Extern { .. } => None,
        }
    }
}

struct ParamInfo {
    name: String,
    ty: Type,
    default: Option<Expression>,
    /// Only meaningful for a receiver. A mutable struct receiver is passed
    /// through so its field writes update the caller; all other struct
    /// arguments are value boundaries and are copied at the call site.
    is_mutable: bool,
}

/// A top-level `let`/`var`/`const`, which functions may reference by name.
#[derive(Clone)]
struct GlobalInfo {
    data_id: DataId,
    ty: Type,
}

/// A generic function or method, kept as a template until a call site fixes its
/// type arguments.
struct GenericFn {
    /// The type that owns it, for a method.
    owner: Option<String>,
    name: String,
    /// The method's own parameters first, then the owner's.
    type_params: Vec<String>,
    /// How many of `type_params` came from the surrounding `impl<T>`.
    owner_param_count: usize,
    params: Vec<Parameter>,
    return_type: Option<lirac::ast::TypeExpr>,
    body: AstBlock,
    span: Span,
}

/// An instantiation waiting to be lowered.
struct PendingInstance {
    key: String,
    template: usize,
    bindings: HashMap<String, Type>,
}

/// A lambda, queued while lowering the function it appears in and emitted
/// afterwards as a standalone function taking its closure as the first
/// argument.
struct PendingLambda {
    symbol: String,
    func_id: FuncId,
    params: Vec<ParamInfo>,
    ret: Type,
    /// Names copied into the closure object, with the types they had at the
    /// point of capture.
    captures: Vec<(String, Type)>,
    body: Expression,
}

/// A named function used as a value, which needs an `(env, args...)` wrapper to
/// be callable through the same path as a lambda.
struct PendingFnWrapper {
    symbol: String,
    func_id: FuncId,
    /// Key of the function the wrapper forwards to.
    target: String,
}

/// A concrete implementation adapter for one interface method.  The adapter
/// has the interface ABI (boxed receiver plus interface-declared arguments)
/// and translates those values to the concrete implementation ABI.
struct PendingInterfaceThunk {
    symbol: String,
    func_id: FuncId,
    source_ty: Type,
    method: layout::InterfaceMethodLayout,
    impl_key: String,
}

/// How a pending spawn thunk invokes its already-evaluated callable.
///
/// The scheduler only knows about a `void(*)(void*)` entry point.  The spawn
/// site therefore records enough ABI information for the thunk to perform the
/// ordinary direct, virtual, or closure call after it has resumed on the
/// child fiber's stack.
enum SpawnTarget {
    Direct {
        key: String,
    },
    Virtual {
        class: String,
        method: String,
        key: String,
    },
    Interface {
        interface: String,
        method: String,
        slot: usize,
        params: Vec<Type>,
        ret: Type,
    },
    Indirect {
        params: Vec<Type>,
        ret: Type,
    },
}

/// A `spawn f(...)` site, queued while lowering the enclosing function and
/// emitted afterwards as a `LiraFiberEntry` thunk.
struct PendingSpawn {
    symbol: String,
    func_id: FuncId,
    target: SpawnTarget,
    /// Types of values captured into the heap-allocated environment.  For an
    /// indirect call the closure is the first slot; direct and virtual calls
    /// store the receiver first when one is required.
    env_types: Vec<Type>,
}

/// A local binding: either an SSA variable or a slot in a global cell.
#[derive(Clone)]
enum Binding {
    Local { var: Variable, ty: Type },
    Global(GlobalInfo),
}

/// Where `break` and `continue` jump to in the innermost loop.
struct LoopFrame {
    continue_to: Block,
    exit: Block,
    exit_used: bool,
}

/// Shared state for lowering one program into one module.
pub struct Lowerer<'a> {
    module: &'a mut dyn Module,
    sema: &'a SemanticTables,
    layouts: LayoutMap,
    pointer_ty: ClifType,
    call_conv: CallConv,
    funcs: HashMap<String, FnInfo>,
    globals: HashMap<String, GlobalInfo>,
    runtime_ids: HashMap<String, FuncId>,
    /// Imported C symbols already declared for `extern fn` calls, keyed by
    /// C symbol name so multiple Lira aliases share one module import.
    extern_import_ids: HashMap<String, FuncId>,
    /// Every `extern fn` actually referenced during lowering, in first-use order.
    referenced_externs: Vec<ExternFnRef>,
    strings: HashMap<String, DataId>,
    spawns: Vec<PendingSpawn>,
    lambdas: Vec<PendingLambda>,
    fn_wrappers: Vec<PendingFnWrapper>,
    /// Layout-aware recursive struct copy helpers, declared lazily by value
    /// boundaries and emitted after the caller that discovered them.
    copy_helpers: HashMap<String, FuncId>,
    pending_copy_helpers: Vec<String>,
    /// Immutable interface metadata and concrete witnesses, emitted lazily.
    interface_specs: HashMap<String, DataId>,
    interface_witnesses: HashMap<String, DataId>,
    pending_interface_thunks: Vec<PendingInterfaceThunk>,
    /// Closure objects standing in for named functions, one per function.
    fn_values: HashMap<String, DataId>,
    /// Virtual method tables, one per class.
    vtables: HashMap<String, DataId>,
    /// Generic function and method templates, indexed by `generic_index`.
    generic_fns: Vec<GenericFn>,
    /// Template lookup by `owner::name`, or `name` for a free function.
    generic_index: HashMap<String, usize>,
    /// Instantiations already declared, and those still to lower.
    instances: HashMap<String, usize>,
    pending_instances: Vec<PendingInstance>,
    /// Generic aggregates whose methods have already been instantiated.
    instantiated_types: HashSet<String>,
    /// Concrete generic aggregate name -> template name and type arguments.
    /// Method-level monomorphisation needs the owner's arguments at a later
    /// call site (`Box$int.map<U>` still carries `T = int`).
    type_instances: HashMap<String, (String, Vec<Type>)>,
    /// Type parameter bindings in force while lowering an instantiation.
    bindings: HashMap<String, Type>,
    next_spawn: usize,
    next_spawn_temp: usize,
    next_string: usize,
    next_lambda: usize,
}

impl<'a> Lowerer<'a> {
    /// Declare a reusable helper for copying one concrete value-struct layout.
    /// Helpers all use the same `(source, context) -> destination` ABI, which
    /// lets recursive and mutually recursive layouts call one another without
    /// inlining a finite recursion depth into every boundary.
    fn ensure_copy_helper(&mut self, name: &str) -> CodegenResult<FuncId> {
        if let Some(func_id) = self.copy_helpers.get(name) {
            return Ok(*func_id);
        }
        let mut sig = Signature::new(self.call_conv);
        sig.params.push(AbiParam::new(self.pointer_ty));
        sig.params.push(AbiParam::new(self.pointer_ty));
        sig.returns.push(AbiParam::new(self.pointer_ty));
        let symbol = format!("lira__copy__{}", sanitise_symbol(name));
        let func_id = self
            .module
            .declare_function(&symbol, Linkage::Local, &sig)
            .map_err(|e| CodegenError::internal(e.to_string()))?;
        self.copy_helpers.insert(name.to_string(), func_id);
        self.pending_copy_helpers.push(name.to_string());
        Ok(func_id)
    }

    /// Intern a static Lira string without needing a function builder.  This
    /// is used by interface metadata, whose relocations are assembled as data
    /// rather than loaded from generated code.
    fn ensure_string_data(&mut self, text: &str) -> CodegenResult<DataId> {
        if let Some(id) = self.strings.get(text) {
            return Ok(*id);
        }
        let bytes = text.as_bytes();
        let mut image = Vec::with_capacity(24 + bytes.len() + 1);
        image.extend_from_slice(&(runtime::KIND_STRING as u32).to_le_bytes());
        image.extend_from_slice(&0u32.to_le_bytes());
        image.extend_from_slice(&(-1i64).to_le_bytes());
        image.extend_from_slice(&(bytes.len() as i64).to_le_bytes());
        image.extend_from_slice(bytes);
        image.push(0);
        let symbol = format!("lira__str__{}", self.next_string);
        self.next_string += 1;
        let mut description = DataDescription::new();
        description.define(image.into_boxed_slice());
        description.set_align(8);
        let id = self
            .module
            .declare_data(&symbol, Linkage::Local, false, false)
            .map_err(|e| CodegenError::internal(e.to_string()))?;
        self.module
            .define_data(id, &description)
            .map_err(|e| CodegenError::internal(e.to_string()))?;
        self.strings.insert(text.to_owned(), id);
        Ok(id)
    }

    pub fn new(
        module: &'a mut dyn Module,
        program: &Program,
        sema: &'a SemanticTables,
    ) -> CodegenResult<Self> {
        let pointer_ty = module.target_config().pointer_type();
        if pointer_ty != types::I64 {
            return Err(CodegenError::unsupported(
                "the native backend targets 64-bit platforms only",
            ));
        }
        // String literals are emitted as pre-built `LiraStr` images with
        // little-endian header words, so a big-endian target would read garbage
        // lengths rather than merely running slowly.
        if module.isa().endianness() != cranelift_codegen::ir::Endianness::Little {
            return Err(CodegenError::unsupported(
                "the native backend targets little-endian platforms only",
            ));
        }
        let call_conv = module.isa().default_call_conv();
        let layouts = LayoutMap::build(program)?;
        Ok(Self {
            module,
            sema,
            layouts,
            pointer_ty,
            call_conv,
            funcs: HashMap::new(),
            globals: HashMap::new(),
            runtime_ids: HashMap::new(),
            extern_import_ids: HashMap::new(),
            referenced_externs: Vec::new(),
            strings: HashMap::new(),
            spawns: Vec::new(),
            lambdas: Vec::new(),
            fn_wrappers: Vec::new(),
            copy_helpers: HashMap::new(),
            pending_copy_helpers: Vec::new(),
            interface_specs: HashMap::new(),
            interface_witnesses: HashMap::new(),
            pending_interface_thunks: Vec::new(),
            fn_values: HashMap::new(),
            vtables: HashMap::new(),
            generic_fns: Vec::new(),
            generic_index: HashMap::new(),
            instances: HashMap::new(),
            pending_instances: Vec::new(),
            instantiated_types: HashSet::new(),
            type_instances: HashMap::new(),
            bindings: HashMap::new(),
            next_spawn: 0,
            next_spawn_temp: 0,
            next_string: 0,
            next_lambda: 0,
        })
    }

    /// Lower a whole program: every function and method, the top-level entry
    /// point, and any `spawn` thunks discovered along the way.
    ///
    /// Returns the id of the generated entry point, which the JIT resolves to an
    /// address and the AOT driver hands to `lira_rt_boot` from `main`.
    pub fn lower_program(&mut self, program: &Program) -> CodegenResult<FuncId> {
        self.declare_functions(program)?;
        self.declare_globals(program)?;

        for (owner, decl) in collect_function_decls(program) {
            let owner = owner.map(|name| self.layouts.canonical_impl_owner(&name));
            if !decl.type_params.is_empty() || decl.owner_type_params.is_some() {
                continue;
            }
            self.lower_function(owner.as_deref(), decl)?;
        }

        let entry_id = self.lower_entry(program)?;

        // These are discovered while lowering, and lowering one can discover
        // more: a lambda body may itself contain a lambda or a spawn.
        loop {
            if let Some(pending) = self.pending_instances.pop() {
                self.lower_instance(&pending)?;
                continue;
            }
            if let Some(pending) = self.lambdas.pop() {
                self.lower_lambda_body(&pending)?;
                continue;
            }
            if let Some(pending) = self.spawns.pop() {
                self.lower_spawn_thunk(&pending)?;
                continue;
            }
            if let Some(pending) = self.fn_wrappers.pop() {
                self.lower_fn_wrapper(&pending)?;
                continue;
            }
            if let Some(name) = self.pending_copy_helpers.pop() {
                self.lower_copy_helper(&name)?;
                continue;
            }
            if let Some(pending) = self.pending_interface_thunks.pop() {
                self.lower_interface_thunk(&pending)?;
                continue;
            }
            break;
        }
        Ok(entry_id)
    }

    /// All `extern fn` symbols actually referenced by the lowered module.
    ///
    /// Drivers such as the JIT validate this list before finalization so
    /// missing host symbols fail with a clean [`CodegenError`] instead of
    /// panicking or falling back to process-wide `dlsym`.
    pub fn referenced_externs(&self) -> &[ExternFnRef] {
        &self.referenced_externs
    }

    /// Resolve a declared function or `extern fn` key to its Cranelift
    /// [`FuncId`], lazily declaring `Linkage::Import` for `extern fn` targets
    /// on first use and recording the reference in [`Self::referenced_externs`].
    pub(super) fn resolve_func_id(&mut self, key: &str) -> CodegenResult<FuncId> {
        let info = self
            .funcs
            .get(key)
            .ok_or_else(|| CodegenError::internal(format!("unknown function `{}`", key)))?;
        match &info.target {
            FnTarget::Local(id) => Ok(*id),
            FnTarget::Extern {
                func_id: Some(id), ..
            } => Ok(*id),
            FnTarget::Extern {
                lira_name,
                host_name,
                c_symbol,
                span,
                func_id: None,
            } => {
                let lira_name = lira_name.clone();
                let host_name = host_name.clone();
                let c_symbol = c_symbol.clone();
                let span = span.clone();
                let params = info.params.clone();
                let ret = info.ret.clone();

                let id = if let Some(&existing) = self.extern_import_ids.get(&c_symbol) {
                    existing
                } else {
                    let sig = self.extern_signature_for(&params, &ret, &lira_name, &span)?;
                    let id = self
                        .module
                        .declare_function(&c_symbol, Linkage::Import, &sig)
                        .map_err(|e| CodegenError::internal(e.to_string()))?;
                    self.extern_import_ids.insert(c_symbol.clone(), id);
                    id
                };

                if let Some(info) = self.funcs.get_mut(key) {
                    if let FnTarget::Extern { func_id, .. } = &mut info.target {
                        *func_id = Some(id);
                    }
                }
                if !self
                    .referenced_externs
                    .iter()
                    .any(|entry| entry.c_symbol == c_symbol && entry.lira_name == lira_name)
                {
                    self.referenced_externs.push(ExternFnRef {
                        lira_name,
                        host_name,
                        c_symbol,
                        span,
                    });
                }
                Ok(id)
            }
        }
    }

    // ---------------------------------------------------------------- //
    // Declaration passes                                                //
    // ---------------------------------------------------------------- //

    fn declare_functions(&mut self, program: &Program) -> CodegenResult<()> {
        let mut seen_extern_c_symbols: HashMap<String, (String, Signature)> = HashMap::new();
        for decl in collect_extern_decls(program) {
            if self.funcs.contains_key(decl.name) {
                return Err(CodegenError::unsupported_at(
                    format!("`{}` is defined more than once", decl.name),
                    decl.span,
                ));
            }

            let mut params = Vec::with_capacity(decl.params.len());
            for param in decl.params {
                let ty = self.resolve_ann(&param.type_ann, &HashSet::new())?;
                if matches!(ty, Type::Void) {
                    return Err(CodegenError::unsupported_at(
                        format!(
                            "`extern fn {}`: parameter `{}` cannot have type `void`",
                            decl.name, param.name
                        ),
                        &param.span,
                    ));
                }
                extern_abi_type(&ty, self.pointer_ty).map_err(|_| {
                    CodegenError::unsupported_at(
                        format!(
                            "`extern fn {}`: parameter `{}` has unsupported C-ABI type `{}` (supported types: int/sized ints, char, float, bool, string, and void return)",
                            decl.name,
                            param.name,
                            ty.display_name()
                        ),
                        &param.span,
                    )
                })?;
                params.push(ParamInfo {
                    name: param.name.clone(),
                    ty,
                    default: param.default.clone(),
                    is_mutable: param.is_mutable,
                });
            }

            let ret = match decl.return_type {
                Some(t) => self.resolve_ann(t, &HashSet::new())?,
                // Unlike unannotated `fn`, the checker types an omitted return
                // type on `extern fn` as `void`.
                None => Type::Void,
            };
            let sig = self.extern_signature_for(&params, &ret, decl.name, decl.span)?;
            let c_symbol = extern_c_symbol_name(decl.host_name);
            if c_symbol == "main"
                || c_symbol == ENTRY_SYMBOL
                || c_symbol.starts_with("lira__")
                || runtime::symbol_names().any(|sym| sym == c_symbol)
            {
                return Err(CodegenError::unsupported_at(
                    format!(
                        "`extern fn {}` (host symbol `{}`) maps to reserved C symbol `{}`",
                        decl.name, decl.host_name, c_symbol
                    ),
                    decl.span,
                ));
            }
            if let Some((existing_host, existing_sig)) = seen_extern_c_symbols.get(&c_symbol) {
                if existing_host != decl.host_name {
                    return Err(CodegenError::unsupported_at(
                        format!(
                            "`extern fn {}` (host symbol `{}`) maps to C symbol `{}`, which collides with host symbol `{}`",
                            decl.name, decl.host_name, c_symbol, existing_host
                        ),
                        decl.span,
                    ));
                }
                if existing_sig != &sig {
                    return Err(CodegenError::unsupported_at(
                        format!(
                            "`extern fn {}` (host symbol `{}`) has a different C-ABI signature than an earlier declaration of `{}`",
                            decl.name, decl.host_name, decl.host_name
                        ),
                        decl.span,
                    ));
                }
            } else {
                seen_extern_c_symbols.insert(c_symbol.clone(), (decl.host_name.to_owned(), sig));
            }

            self.funcs.insert(
                decl.name.to_owned(),
                FnInfo {
                    symbol: c_symbol.clone(),
                    target: FnTarget::Extern {
                        lira_name: decl.name.to_owned(),
                        host_name: decl.host_name.to_owned(),
                        c_symbol,
                        span: decl.span.clone(),
                        func_id: None,
                    },
                    params,
                    ret,
                    owner: None,
                },
            );
        }
        for (owner, decl) in collect_function_decls(program) {
            let owner = owner.map(|name| self.layouts.canonical_impl_owner(&name));
            // A generic declaration has no single body to emit: it becomes a
            // template, and each concrete use adds an instantiation.
            if !decl.type_params.is_empty() || decl.owner_type_params.is_some() {
                let mut type_params = decl.type_params.to_vec();
                if let Some(owner_params) = decl.owner_type_params {
                    for param in owner_params {
                        if !type_params.iter().any(|p| p.name == param.name) {
                            type_params.push(param.clone());
                        }
                    }
                }
                let owner_param_count = type_params.len() - decl.type_params.len();
                let index = self.generic_fns.len();
                self.generic_fns.push(GenericFn {
                    owner: owner.clone(),
                    name: decl.name.to_string(),
                    type_params: type_params.iter().map(|p| p.name.clone()).collect(),
                    owner_param_count,
                    params: decl.params.to_vec(),
                    return_type: decl.return_type.cloned(),
                    body: decl.body.clone(),
                    span: decl.span.clone(),
                });
                self.generic_index
                    .insert(fn_key(owner.as_deref(), decl.name), index);
                continue;
            }

            let key = fn_key(owner.as_deref(), decl.name);
            let symbol = format!("lira__{}", sanitise_symbol(&key));
            if self.funcs.contains_key(&key) {
                return Err(CodegenError::unsupported_at(
                    format!("`{}` is defined more than once", key),
                    decl.span,
                ));
            }

            let mut params = Vec::with_capacity(decl.params.len());
            for param in decl.params {
                let ty = if is_receiver(&param.name) {
                    match &owner {
                        Some(type_name) => self.user_type(type_name),
                        None => {
                            return Err(CodegenError::unsupported_at(
                                "`self` outside of a method",
                                &param.span,
                            ))
                        }
                    }
                } else {
                    self.resolve_ann(&param.type_ann, &HashSet::new())?
                };
                params.push(ParamInfo {
                    name: param.name.clone(),
                    ty,
                    default: param.default.clone(),
                    is_mutable: param.is_mutable,
                });
            }
            let ret = match decl.return_type {
                Some(t) => self.resolve_ann(t, &HashSet::new())?,
                // The checker and bytecode VM deliberately make an omitted
                // return annotation dynamic.  Treating it as `void` silently
                // discarded `return value` in otherwise valid untyped
                // functions.
                None => Type::Any,
            };

            let sig = self.signature_for(&params, &ret)?;
            let func_id = self
                .module
                .declare_function(&symbol, Linkage::Local, &sig)
                .map_err(|e| CodegenError::internal(e.to_string()))?;

            self.funcs.insert(
                key,
                FnInfo {
                    symbol,
                    target: FnTarget::Local(func_id),
                    params,
                    ret,
                    owner: owner.clone(),
                },
            );
        }
        Ok(())
    }

    fn declare_globals(&mut self, program: &Program) -> CodegenResult<()> {
        // Globals are declared in source order, so an initialiser can only refer
        // to names already settled; `known` is what inference resolves against.
        let mut known: HashMap<String, Type> = HashMap::new();
        for stmt in &program.statements {
            let (name, ty) = match &stmt.kind {
                StatementKind::VarDecl {
                    pattern,
                    type_ann,
                    initializer,
                    ..
                } => {
                    let PatternKind::Variable(name) = &pattern.kind else {
                        // A destructuring declaration binds several names at
                        // once. Rather than mint a global cell for each, they
                        // become locals of the entry function — visible to the
                        // rest of the top level, but not to other functions.
                        continue;
                    };
                    let ty = self.declared_type(
                        type_ann.as_ref(),
                        self.refined_binding_type(pattern.id)
                            .as_ref()
                            .or_else(|| self.sema.pattern_types.get(&pattern.id)),
                        self.sema.stmt_types.get(&stmt.id),
                        initializer.as_ref(),
                        &known,
                    );
                    let Some(ty) = ty else {
                        return Err(CodegenError::unsupported_at(
                            format!("cannot infer the type of `{}`", name),
                            &stmt.span,
                        ));
                    };
                    let ty =
                        self.materialize_declared_type(ty, initializer.as_ref(), &stmt.span)?;
                    (name.clone(), ty)
                }
                StatementKind::ConstDecl {
                    name,
                    type_ann,
                    initializer,
                } => {
                    let ty = self
                        .declared_type(
                            type_ann.as_ref(),
                            None,
                            self.sema.stmt_types.get(&stmt.id),
                            Some(initializer),
                            &known,
                        )
                        .ok_or_else(|| {
                            CodegenError::unsupported_at(
                                format!("cannot infer the type of `{}`", name),
                                &stmt.span,
                            )
                        })?;
                    let ty = self.materialize_declared_type(ty, Some(initializer), &stmt.span)?;
                    (name.clone(), ty)
                }
                _ => continue,
            };

            // Reject up front rather than at first use, so an unsupported global
            // type is reported once with its declaration site.
            repr_of(&ty).map_err(|e| match e {
                CodegenError::Unsupported { message, .. } => {
                    CodegenError::unsupported_at(message, &stmt.span)
                }
                other => other,
            })?;

            // A name can be declared more than once at the top level — two
            // merged modules, or a `var` reassigned by redeclaration. The first
            // cell stands; later declarations store into it.
            if let Some(existing) = self.globals.get(&name) {
                known.insert(name.clone(), existing.ty.clone());
                continue;
            }

            let symbol = format!("lira__global__{}", name);
            let mut description = DataDescription::new();
            // Every global is one 8-byte cell: a scalar, or a pointer to a heap
            // object. Zero doubles as `0`, `false` and `null`.
            description.define_zeroinit(SLOT_SIZE as usize);
            description.set_align(8);
            let data_id = self
                .module
                .declare_data(&symbol, Linkage::Local, true, false)
                .map_err(|e| CodegenError::internal(e.to_string()))?;
            self.module
                .define_data(data_id, &description)
                .map_err(|e| CodegenError::internal(e.to_string()))?;
            known.insert(name.clone(), ty.clone());
            self.globals.insert(name, GlobalInfo { data_id, ty });
        }
        Ok(())
    }

    /// Settle a declaration's type from the annotation, the checker's tables, or
    /// the initialiser — whichever is both present and concrete.
    fn declared_type(
        &self,
        annotation: Option<&lirac::ast::TypeExpr>,
        pattern_ty: Option<&Type>,
        stmt_ty: Option<&Type>,
        initializer: Option<&Expression>,
        known: &HashMap<String, Type>,
    ) -> Option<Type> {
        let annotated = annotation
            .map(|ann| self.normalize(layout::type_of_ann(ann)))
            .and_then(|ty| {
                if matches!(ty, Type::Any) {
                    Some(ty)
                } else {
                    self.native_concrete(ty)
                }
            });
        if annotated.is_some() {
            return annotated;
        }

        let resolve = |name: &str| known.get(name).cloned();
        if initializer.is_some_and(|init| dynamic_any_expression_with(self, &resolve, init)) {
            return Some(Type::Any);
        }

        // The checker uses the source spelling `Range` for range expressions,
        // but native lowering needs the compiler-private layout so a user
        // `struct Range` remains distinct. Preserve that structural type for
        // an unannotated range initializer instead of letting the checker's
        // binding table reintroduce the source name.
        if initializer.is_some_and(|init| matches!(init.kind, ExpressionKind::Range { .. })) {
            return initializer
                .and_then(|init| infer_or_checked_with(self, &resolve, init))
                .and_then(|ty| self.native_concrete(ty));
        }

        pattern_ty
            .cloned()
            .map(|t| self.normalize(t))
            .and_then(|ty| self.native_concrete(ty))
            .or_else(|| {
                stmt_ty
                    .cloned()
                    .map(|t| self.normalize(t))
                    .and_then(|ty| self.native_concrete(ty))
            })
            .or_else(|| {
                initializer
                    .and_then(|init| infer_or_checked_with(self, &resolve, init))
                    .and_then(|ty| self.native_concrete(ty))
            })
            .or_else(|| {
                // `let ch = chan(5)` has no better answer than `any`. That is
                // still pointer-shaped and storable; an operation that needs a
                // sharper type fails later, at the use, with a clearer message.
                match initializer.and_then(|init| infer_or_checked_with(self, &resolve, init)) {
                    Some(Type::Any) => Some(Type::Any),
                    _ => None,
                }
            })
    }

    /// The checker's final type for a declaration. This can be sharper than
    /// the initializer's recorded type: later `push`/`send` operations refine
    /// an empty array or channel even though its initializer was originally
    /// checked as `[unknown]` / `Channel<unknown>`.
    fn refined_binding_type(&self, declaration: NodeId) -> Option<Type> {
        let symbol = self.sema.symbol_refs.get(&declaration)?;
        let ty = self
            .sema
            .symbols
            .get(symbol)
            .map(|entry| self.normalize(entry.ty.clone()))?;
        self.native_concrete(ty)
    }

    /// A checker binding is usable by native lowering only once it names a
    /// concrete representation. In particular, generic aggregates are recorded
    /// by the checker under their erased template name (`Box`/`Opt`); accepting
    /// that spelling here would defer the failure until field or pattern code.
    fn native_concrete(&self, ty: Type) -> Option<Type> {
        concrete(ty).filter(|ty| !is_uninformative(self, ty))
    }

    /// Ensure a generic aggregate inferred from a top-level literal has a
    /// concrete layout and a recorded owner-to-arguments mapping before later
    /// declarations use it. Function-local literals are materialized by
    /// `lower_struct_literal`/`lower_enum_construction`; globals are lowered
    /// after this declaration pass, so they need the same eager step here.
    fn materialize_declared_type(
        &mut self,
        ty: Type,
        initializer: Option<&Expression>,
        span: &Span,
    ) -> CodegenResult<Type> {
        let (Type::Struct(name) | Type::Class(name) | Type::Enum(name)) = &ty else {
            return Ok(ty);
        };
        if self.layouts.structs.contains_key(name) || self.layouts.enums.contains_key(name) {
            return Ok(ty);
        }
        let Some(template) = self.generic_template_name(name).map(str::to_owned) else {
            return Ok(ty);
        };
        let Some(initializer) = initializer else {
            return Ok(ty);
        };
        let args = match (&initializer.kind, self.layouts.generics.get(&template)) {
            (
                ExpressionKind::StructLiteral {
                    name: Some(literal_name),
                    fields,
                },
                Some(_),
            ) if literal_name == &template => {
                let resolve = |name: &str| self.globals.get(name).map(|global| global.ty.clone());
                generic_literal_args(self, &resolve, &template, fields)
            }
            _ => None,
        };
        let Some(args) = args else {
            return Ok(ty);
        };
        self.instantiate_type(&template, &args, span)
    }

    fn signature_for(&self, params: &[ParamInfo], ret: &Type) -> CodegenResult<Signature> {
        let mut sig = Signature::new(self.call_conv);
        for param in params {
            let repr = repr_of(&param.ty)?;
            if let Some(clif) = repr.clif(self.pointer_ty) {
                sig.params.push(AbiParam::new(clif));
            } else {
                return Err(CodegenError::unsupported(format!(
                    "parameter `{}` has type `void`",
                    param.name
                )));
            }
        }
        if let Some(clif) = repr_of(ret)?.clif(self.pointer_ty) {
            sig.returns.push(AbiParam::new(clif));
        }
        Ok(sig)
    }

    /// Build the C-ABI Cranelift signature for an `extern fn` declaration.
    fn extern_signature_for(
        &self,
        params: &[ParamInfo],
        ret: &Type,
        fn_name: &str,
        span: &Span,
    ) -> CodegenResult<Signature> {
        let mut sig = Signature::new(self.call_conv);
        for param in params {
            let clif = extern_abi_type(&param.ty, self.pointer_ty)
                .map_err(|_| {
                    CodegenError::unsupported_at(
                        format!(
                            "`extern fn {}`: parameter `{}` has unsupported C-ABI type `{}` (supported types: int/sized ints, char, float, bool, string, and void return)",
                            fn_name,
                            param.name,
                            param.ty.display_name()
                        ),
                        span,
                    )
                })?
                .ok_or_else(|| {
                    CodegenError::unsupported_at(
                        format!(
                            "`extern fn {}`: parameter `{}` cannot have type `void`",
                            fn_name, param.name
                        ),
                        span,
                    )
                })?;
            sig.params.push(AbiParam::new(clif));
        }
        let ret_clif = extern_abi_type(ret, self.pointer_ty).map_err(|_| {
            CodegenError::unsupported_at(
                format!(
                    "`extern fn {}`: return type `{}` is not supported at the native C-ABI boundary (supported types: int/sized ints, char, float, bool, string, void)",
                    fn_name,
                    ret.display_name()
                ),
                span,
            )
        })?;
        if let Some(clif) = ret_clif {
            sig.returns.push(AbiParam::new(clif));
        }
        Ok(sig)
    }

    /// Build a Cranelift [`Signature`] for an indirect or adapter call from
    /// parameter types and a return type.
    fn signature_for_types<'t>(
        &self,
        params: impl IntoIterator<Item = &'t Type>,
        ret: &Type,
        void_param_error: impl Fn() -> CodegenError,
    ) -> CodegenResult<Signature> {
        let mut sig = Signature::new(self.call_conv);
        for ty in params {
            let clif = repr_of(ty)?
                .clif(self.pointer_ty)
                .ok_or_else(&void_param_error)?;
            sig.params.push(AbiParam::new(clif));
        }
        if let Some(clif) = repr_of(ret)?.clif(self.pointer_ty) {
            sig.returns.push(AbiParam::new(clif));
        }
        Ok(sig)
    }

    // ---------------------------------------------------------------- //
    // Type helpers                                                      //
    // ---------------------------------------------------------------- //

    /// Resolve a type name against the built-in types and the program's layouts.
    ///
    /// `impl int { fn abs(self) -> int { ... } }` is how the standard library is
    /// written, so `self` in an impl block is not always an aggregate.
    fn user_type(&self, name: &str) -> Type {
        if let Some(primitive) = layout::primitive_type(name) {
            return primitive;
        }
        // `type Integer = int` makes `Integer` a spelling of `int`, not a type
        // of its own; resolve it before anything asks for a layout.
        if let Some(target) = self.layouts.resolve_alias(name) {
            return self.normalize(target);
        }
        if self.layouts.interfaces.contains_key(name) {
            Type::Interface(name.to_string())
        } else if self.layouts.enums.contains_key(name) {
            Type::Enum(name.to_string())
        } else if let Some(element) = array_impl_element(name) {
            Type::Array(Box::new(element))
        } else {
            Type::Struct(name.to_string())
        }
    }

    /// The checker and the AST both spell a user type as `Struct(name)` when
    /// they have not distinguished it from an enum; settle that here.
    fn normalize(&self, ty: Type) -> Type {
        // Inside an instantiation, a type parameter stands for a concrete type.
        let ty = if self.bindings.is_empty() {
            ty
        } else {
            substitute(&ty, &self.bindings)
        };
        match ty {
            Type::Result { ok_type, err_type } => Type::Result {
                ok_type: Box::new(self.normalize(*ok_type)),
                err_type: Box::new(self.normalize(*err_type)),
            },
            Type::Struct(name) | Type::Class(name) | Type::Enum(name) => {
                if let Some(instance) = self.sema.generic_type_instances.get(&name) {
                    let args: Vec<Type> = instance
                        .args
                        .iter()
                        .cloned()
                        .map(|arg| self.normalize(arg))
                        .collect();
                    self.user_type(&layout::mangle(&instance.base_name, &args))
                } else {
                    self.user_type(&name)
                }
            }
            Type::Array(inner) => Type::Array(Box::new(self.normalize(*inner))),
            Type::Channel(inner) => Type::Channel(Box::new(self.normalize(*inner))),
            Type::Map(key, value) => Type::Map(
                Box::new(self.normalize(*key)),
                Box::new(self.normalize(*value)),
            ),
            Type::Tuple(items) => {
                Type::Tuple(items.into_iter().map(|item| self.normalize(item)).collect())
            }
            Type::Function {
                params,
                return_type,
                required_params,
            } => Type::Function {
                params: params
                    .into_iter()
                    .map(|param| self.normalize(param))
                    .collect(),
                return_type: Box::new(self.normalize(*return_type)),
                required_params,
            },
            Type::Optional(inner) => Type::Optional(Box::new(self.normalize(*inner))),
            other => other,
        }
    }

    /// The checked type of an expression.
    fn ty_of(&self, expr: &Expression) -> CodegenResult<Type> {
        if let Some(ty) = self.sema.expr_types.get(&expr.id) {
            return Ok(self.normalize(ty.clone()));
        }
        // The checker records a type for every expression it visits. Literals
        // are still worth answering directly: they are the one case that can
        // appear in a position the checker skipped (for example a default
        // argument that was never instantiated).
        Ok(match &expr.kind {
            ExpressionKind::IntLiteral(_) => Type::Int,
            ExpressionKind::FloatLiteral(_) => Type::Float,
            ExpressionKind::StringLiteral(_) => Type::String,
            ExpressionKind::CharLiteral(_) => Type::Char,
            ExpressionKind::BoolLiteral(_) => Type::Bool,
            // A call whose callee the backend does not know is the usual cause
            // here — normally a built-in the native runtime has not grown yet.
            // Naming it beats reporting a missing type.
            ExpressionKind::Call { callee, .. } => {
                if let ExpressionKind::Identifier(name) = &callee.kind {
                    return Err(CodegenError::unsupported_at(
                        format!("unknown function `{}`", name),
                        &expr.span,
                    ));
                }
                return Err(CodegenError::unsupported_at(
                    "the type checker did not record a type for this call",
                    &expr.span,
                ));
            }
            ExpressionKind::MethodCall { method, .. } => {
                return Err(CodegenError::unsupported_at(
                    format!("`.{}()` is not lowered by the native backend yet", method),
                    &expr.span,
                ))
            }
            _ => {
                return Err(CodegenError::unsupported_at(
                    "the type checker did not record a type for this expression",
                    &expr.span,
                ))
            }
        })
    }
}

/// Whether a parameter name is a method receiver. Lira accepts both spellings.
fn is_receiver(name: &str) -> bool {
    name == "self" || name == "this"
}

/// Key under which a function is registered: `name` for free functions,
/// `Type::name` for methods.
fn fn_key(owner: Option<&str>, name: &str) -> String {
    match owner {
        Some(type_name) => format!("{}::{}", type_name, name),
        None => name.to_string(),
    }
}

/// A function declaration paired with the type that owns it, if any.
struct FnDeclRef<'p> {
    name: &'p str,
    type_params: &'p [lirac::ast::TypeParam],
    /// Type parameters of the surrounding `impl<T> ...`, if any.
    owner_type_params: Option<&'p [lirac::ast::TypeParam]>,
    params: &'p [Parameter],
    return_type: Option<&'p lirac::ast::TypeExpr>,
    body: &'p AstBlock,
    span: &'p Span,
}

/// Gather every function and method in declaration order, including those
/// nested inside `struct`, `class` and `impl` bodies.
fn collect_function_decls(program: &Program) -> Vec<(Option<String>, FnDeclRef<'_>)> {
    let mut out = Vec::new();
    collect_decls_in(&program.statements, None, None, &mut out);
    out
}

fn collect_decls_in<'p>(
    statements: &'p [Statement],
    owner: Option<&str>,
    owner_type_params: Option<&'p [lirac::ast::TypeParam]>,
    out: &mut Vec<(Option<String>, FnDeclRef<'p>)>,
) {
    for stmt in statements {
        match &stmt.kind {
            StatementKind::FnDecl {
                name,
                type_params,
                params,
                return_type,
                body,
                ..
            } => out.push((
                owner.map(|o| o.to_string()),
                FnDeclRef {
                    name,
                    type_params,
                    owner_type_params: owner_type_params.filter(|p| !p.is_empty()),
                    params,
                    return_type: return_type.as_ref(),
                    body,
                    span: &stmt.span,
                },
            )),
            StatementKind::StructDecl {
                name,
                type_params,
                methods,
                ..
            } => collect_decls_in(
                methods,
                Some(name),
                (!type_params.is_empty()).then_some(type_params.as_slice()),
                out,
            ),
            StatementKind::ClassDecl { name, methods, .. } => {
                collect_decls_in(methods, Some(name), None, out)
            }
            StatementKind::ImplDecl {
                type_name,
                type_params,
                methods,
                ..
            } => collect_decls_in(
                methods,
                Some(type_name),
                (!type_params.is_empty()).then_some(type_params.as_slice()),
                out,
            ),
            StatementKind::Block(block) => {
                collect_decls_in(&block.statements, owner, owner_type_params, out)
            }
            _ => {}
        }
    }
}

/// An `extern fn` declaration gathered from a program.
struct ExternDeclRef<'p> {
    name: &'p str,
    host_name: &'p str,
    params: &'p [Parameter],
    return_type: Option<&'p lirac::ast::TypeExpr>,
    span: &'p Span,
}

/// Gather every `extern fn` declaration in declaration order.
fn collect_extern_decls(program: &Program) -> Vec<ExternDeclRef<'_>> {
    let mut out = Vec::new();
    collect_extern_decls_in(&program.statements, &mut out);
    out
}

fn collect_extern_decls_in<'p>(statements: &'p [Statement], out: &mut Vec<ExternDeclRef<'p>>) {
    for stmt in statements {
        match &stmt.kind {
            StatementKind::ExternFn {
                name,
                host_name,
                params,
                return_type,
                ..
            } => out.push(ExternDeclRef {
                name,
                host_name,
                params,
                return_type: return_type.as_ref(),
                span: &stmt.span,
            }),
            StatementKind::Block(block) => collect_extern_decls_in(&block.statements, out),
            _ => {}
        }
    }
}

/// True when a top-level statement is a declaration rather than something the
/// entry point should execute.
fn is_declaration(stmt: &Statement) -> bool {
    matches!(
        stmt.kind,
        StatementKind::FnDecl { .. }
            | StatementKind::ExternFn { .. }
            | StatementKind::StructDecl { .. }
            | StatementKind::ClassDecl { .. }
            | StatementKind::EnumDecl { .. }
            | StatementKind::InterfaceDecl { .. }
            | StatementKind::TraitDecl { .. }
            | StatementKind::ImplDecl { .. }
            | StatementKind::TypeAlias { .. }
            | StatementKind::Import { .. }
            | StatementKind::Use { .. }
    )
}

// ====================================================================== //
// Function lowering                                                       //
// ====================================================================== //

impl<'a> Lowerer<'a> {
    fn lower_function(&mut self, owner: Option<&str>, decl: FnDeclRef<'_>) -> CodegenResult<()> {
        let key = fn_key(owner, decl.name);
        self.lower_function_as(&key, decl)
    }

    /// Lower a function body under an explicit registration key, which is how an
    /// instantiation reuses the template's AST.
    fn lower_function_as(&mut self, key: &str, decl: FnDeclRef<'_>) -> CodegenResult<()> {
        let info = self
            .funcs
            .get(key)
            .ok_or_else(|| CodegenError::internal(format!("`{}` was never declared", key)))?;
        let func_id = info
            .local_func_id()
            .ok_or_else(|| CodegenError::internal(format!("`{}` is an extern function", key)))?;
        let symbol = info.symbol.clone();
        let ret_ty = info.ret.clone();
        let params: Vec<(String, Type)> = info
            .params
            .iter()
            .map(|p| (p.name.clone(), p.ty.clone()))
            .collect();
        let sig = self.signature_for(&info.params, &info.ret)?;

        let frontend_config = self.module.target_config();
        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        let mut builder_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let mut gen = FuncGen::new(self, builder, ret_ty.clone());
            gen.push_scope();
            for (index, (name, ty)) in params.iter().enumerate() {
                let value = gen.builder.block_params(entry)[index];
                gen.declare_local(name, ty.clone(), Some(value))?;
                // The parser normalises a `this` parameter to `self`, but the
                // body keeps whichever spelling was written. Bind both.
                if is_receiver(name) {
                    gen.alias_receiver(name);
                }
            }

            // A body may end in a bare expression rather than a `return` —
            // `fn f() -> string { match x { ... } }` is the common shape.
            let expected = (!matches!(ret_ty, Type::Void)).then(|| ret_ty.clone());
            let (tail, terminated) = gen.lower_block_value(decl.body, expected.as_ref())?;
            if !terminated {
                match (&ret_ty, tail) {
                    (Type::Void, _) => {
                        gen.builder.ins().return_(&[]);
                    }
                    (_, Some(value)) => {
                        gen.builder.ins().return_(&[value]);
                    }
                    (Type::Any, None) => {
                        // An unannotated function is dynamically typed.  Just
                        // like the bytecode VM, falling off its end produces
                        // `null`; requiring an explicit value here rejected
                        // ordinary effect-only `fn main()` and worker bodies.
                        let null = gen.call_rt_value("lira_rt_any_null", &[])?;
                        gen.builder.ins().return_(&[null]);
                    }
                    (_, None) => {
                        return Err(CodegenError::unsupported_at(
                            format!(
                                "`{}` can finish without returning a `{}`",
                                decl.name,
                                ret_ty.display_name()
                            ),
                            decl.span,
                        ))
                    }
                }
            }
            gen.pop_scope();
            gen.builder.seal_all_blocks();
            gen.builder.finalize(frontend_config);
        }

        self.module
            .define_function(func_id, &mut ctx)
            .map_err(|error| {
                CodegenError::internal(format!("{symbol}: {error}\n{}", ctx.func.display()))
            })?;
        self.module.clear_context(&mut ctx);
        Ok(())
    }

    /// Build fiber 0's entry point out of the program's top-level statements.
    ///
    /// `fn main()` is invoked afterwards, mirroring the bytecode backend — and
    /// skipped when the top level already calls it, so the common
    /// `fn main() {...}` + `main()` pairing does not run twice.
    fn lower_entry(&mut self, program: &Program) -> CodegenResult<FuncId> {
        let mut sig = Signature::new(self.call_conv);
        sig.params.push(AbiParam::new(self.pointer_ty)); // unused fiber env
        let func_id = self
            .module
            .declare_function(ENTRY_SYMBOL, Linkage::Export, &sig)
            .map_err(|e| CodegenError::internal(e.to_string()))?;

        let top_level_calls_main = program.statements.iter().any(|stmt| {
            let StatementKind::Expression(expr) = &stmt.kind else {
                return false;
            };
            let ExpressionKind::Call { callee, args, .. } = &expr.kind else {
                return false;
            };
            args.is_empty()
                && matches!(&callee.kind, ExpressionKind::Identifier(name) if name == "main")
        });
        let call_main = !top_level_calls_main
            && self
                .funcs
                .get("main")
                .is_some_and(|info| !info.is_extern() && info.params.is_empty());

        let frontend_config = self.module.target_config();
        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        let mut builder_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let pointer_ty = self.pointer_ty;
            let mut gen = FuncGen::new(self, builder, Type::Void);
            gen.push_scope();
            // Data cells live in the generated image rather than on a fiber
            // stack. Register every cell once before user code can allocate so
            // a global is a tracing root even when it is its sole owner.
            let global_slots: Vec<DataId> = gen.l.globals.values().map(|g| g.data_id).collect();
            for data_id in global_slots {
                let gv = gen.global_value(data_id);
                let slot = gen.builder.ins().symbol_value(pointer_ty, gv);
                gen.call_rt("lira_gc_register_root_slot", &[slot])?;
            }
            let mut terminated = false;
            for stmt in &program.statements {
                if is_declaration(stmt) {
                    continue;
                }
                if terminated {
                    break;
                }
                terminated = gen.lower_stmt(stmt)?;
            }
            if !terminated {
                if call_main {
                    let main_ref = gen.func_ref("main")?;
                    gen.builder.ins().call(main_ref, &[]);
                }
                gen.builder.ins().return_(&[]);
            }
            gen.pop_scope();
            gen.builder.seal_all_blocks();
            gen.builder.finalize(frontend_config);
        }

        self.module
            .define_function(func_id, &mut ctx)
            .map_err(|error| {
                CodegenError::internal(format!("{ENTRY_SYMBOL}: {error}\n{}", ctx.func.display()))
            })?;
        self.module.clear_context(&mut ctx);
        Ok(func_id)
    }
}

// ====================================================================== //
// Per-function code generation                                            //
// ====================================================================== //

struct FuncGen<'a, 'b, 'c> {
    l: &'a mut Lowerer<'b>,
    builder: FunctionBuilder<'c>,
    scopes: Vec<HashMap<String, Binding>>,
    loops: Vec<LoopFrame>,
    func_refs: HashMap<FuncId, FuncRef>,
    data_refs: HashMap<DataId, cranelift_codegen::ir::GlobalValue>,
    /// Whether the block currently being filled already has a terminator.
    /// `cranelift-frontend` keeps that state private, and expression lowering
    /// needs it: a block expression can end in `return`.
    terminated: bool,
    return_ty: Type,
}

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    fn is_value_struct_type(&self, ty: &Type) -> bool {
        let ty = self.l.normalize(ty.clone());
        let (Type::Struct(name) | Type::Class(name)) = ty else {
            return false;
        };
        // The compiler-created range has struct-shaped storage, but it is a
        // reference-like runtime object. It is intentionally excluded from
        // value-copy helpers; source code cannot name this private type.
        if name == layout::RANGE_TYPE {
            return false;
        }
        self.l
            .layouts
            .structs
            .get(&name)
            .is_some_and(|layout| !layout.is_class)
    }

    fn is_copyable_value_type(&self, ty: &Type) -> bool {
        match self.l.normalize(ty.clone()) {
            Type::Tuple(_) => true,
            Type::Optional(inner) => self.is_copyable_value_type(&inner),
            ty => self.is_value_struct_type(&ty),
        }
    }

    fn method_receiver_value(
        &mut self,
        receiver: &Expression,
        receiver_ty: &Type,
        key: &str,
    ) -> CodegenResult<Value> {
        let mutable = self
            .l
            .funcs
            .get(key)
            .and_then(|info| info.params.first())
            .is_some_and(|param| param.is_mutable)
            || self
                .l
                .generic_index
                .get(key)
                .and_then(|index| self.l.generic_fns.get(*index))
                .and_then(|template| template.params.first())
                .is_some_and(|param| param.is_mutable);
        if mutable && self.is_value_struct_type(receiver_ty) {
            self.lower_lvalue_value(receiver)
        } else {
            self.lower_expr_value(receiver, receiver_ty)
        }
    }

    fn method_receiver_for_key(
        &mut self,
        receiver: &Expression,
        receiver_ty: &Type,
        key: &str,
    ) -> CodegenResult<Option<Value>> {
        let takes_self = self.l.funcs.get(key).is_some_and(|info| {
            info.owner.is_some()
                && info
                    .params
                    .first()
                    .is_some_and(|param| is_receiver(&param.name))
        }) || self
            .l
            .generic_index
            .get(key)
            .and_then(|index| self.l.generic_fns.get(*index))
            .is_some_and(|template| {
                template
                    .params
                    .first()
                    .is_some_and(|param| is_receiver(&param.name))
            });
        if takes_self {
            Ok(Some(self.method_receiver_value(
                receiver,
                receiver_ty,
                key,
            )?))
        } else {
            Ok(None)
        }
    }

    fn new(l: &'a mut Lowerer<'b>, builder: FunctionBuilder<'c>, return_ty: Type) -> Self {
        Self {
            l,
            builder,
            scopes: Vec::new(),
            loops: Vec::new(),
            func_refs: HashMap::new(),
            data_refs: HashMap::new(),
            terminated: false,
            return_ty,
        }
    }

    fn pointer_ty(&self) -> ClifType {
        self.l.pointer_ty
    }

    // ------------------------------------------------------------------ //
    // Scopes                                                              //
    // ------------------------------------------------------------------ //

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn declare_local(
        &mut self,
        name: &str,
        ty: Type,
        init: Option<Value>,
    ) -> CodegenResult<Variable> {
        let ty = self.l.normalize(ty);
        let repr = repr_of(&ty)?;
        let clif = repr.clif(self.pointer_ty()).ok_or_else(|| {
            CodegenError::unsupported(format!("`{}` would have type `void`", name))
        })?;
        let var = self.builder.declare_var(clif);
        let value = match init {
            Some(value) => value,
            None => self.zero_of(repr),
        };
        self.builder.def_var(var, value);
        self.scopes
            .last_mut()
            .expect("a scope is always open while lowering")
            .insert(name.to_string(), Binding::Local { var, ty });
        Ok(var)
    }

    /// Make both spellings of the receiver resolve to the same binding.
    fn alias_receiver(&mut self, declared: &str) {
        let other = if declared == "self" { "this" } else { "self" };
        let Some(binding) = self.lookup(declared) else {
            return;
        };
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(other.to_string(), binding);
        }
    }

    fn lookup(&self, name: &str) -> Option<Binding> {
        for scope in self.scopes.iter().rev() {
            if let Some(binding) = scope.get(name) {
                return Some(binding.clone());
            }
        }
        self.l.globals.get(name).cloned().map(Binding::Global)
    }

    fn zero_of(&mut self, repr: Repr) -> Value {
        match repr {
            Repr::Int => self.builder.ins().iconst(types::I64, 0),
            Repr::Float => self.builder.ins().f64const(0.0),
            Repr::Bool => self.builder.ins().iconst(types::I8, 0),
            Repr::Ref => {
                let ptr = self.pointer_ty();
                self.builder.ins().iconst(ptr, 0)
            }
            Repr::Void => unreachable!("void values are never materialised"),
        }
    }

    // ------------------------------------------------------------------ //
    // References to other functions and data                              //
    // ------------------------------------------------------------------ //

    fn func_ref_by_id(&mut self, func_id: FuncId) -> FuncRef {
        if let Some(existing) = self.func_refs.get(&func_id) {
            return *existing;
        }
        let func_ref = self
            .l
            .module
            .declare_func_in_func(func_id, self.builder.func);
        self.func_refs.insert(func_id, func_ref);
        func_ref
    }

    fn func_ref(&mut self, key: &str) -> CodegenResult<FuncRef> {
        let func_id = self.l.resolve_func_id(key)?;
        Ok(self.func_ref_by_id(func_id))
    }

    /// Declare (once per module) and reference a runtime symbol.
    fn rt_ref(&mut self, name: &str) -> CodegenResult<FuncRef> {
        let func_id = match self.l.runtime_ids.get(name) {
            Some(id) => *id,
            None => {
                let sig = runtime::signature(name, self.l.call_conv, self.l.pointer_ty)?;
                let id = self
                    .l
                    .module
                    .declare_function(name, Linkage::Import, &sig)
                    .map_err(|e| CodegenError::internal(e.to_string()))?;
                self.l.runtime_ids.insert(name.to_string(), id);
                id
            }
        };
        Ok(self.func_ref_by_id(func_id))
    }

    /// Call a runtime function, returning its single result if it has one.
    fn call_rt(&mut self, name: &str, args: &[Value]) -> CodegenResult<Option<Value>> {
        let func_ref = self.rt_ref(name)?;
        let call = self.builder.ins().call(func_ref, args);
        let results = self.builder.inst_results(call);
        Ok(results.first().copied())
    }

    fn call_rt_value(&mut self, name: &str, args: &[Value]) -> CodegenResult<Value> {
        self.call_rt(name, args)?
            .ok_or_else(|| CodegenError::internal(format!("`{}` returned no value", name)))
    }

    /// Switch to `block` and reset the terminator flag, which tracks whether the
    /// block being filled has already been closed.
    fn goto(&mut self, block: Block) {
        self.builder.switch_to_block(block);
        self.terminated = false;
    }

    fn jump_to(&mut self, block: Block, args: &[Value]) {
        let args: Vec<_> = args.iter().map(|v| (*v).into()).collect();
        self.builder.ins().jump(block, &args);
        self.terminated = true;
    }

    fn global_value(&mut self, data_id: DataId) -> cranelift_codegen::ir::GlobalValue {
        if let Some(existing) = self.data_refs.get(&data_id) {
            return *existing;
        }
        let gv = self
            .l
            .module
            .declare_data_in_func(data_id, self.builder.func);
        self.data_refs.insert(data_id, gv);
        gv
    }

    // ------------------------------------------------------------------ //
    // Bindings and memory                                                 //
    // ------------------------------------------------------------------ //

    fn load_binding(&mut self, binding: &Binding) -> Value {
        match binding {
            Binding::Local { var, .. } => self.builder.use_var(*var),
            Binding::Global(global) => {
                let gv = self.global_value(global.data_id);
                let ptr = self.pointer_ty();
                let addr = self.builder.ins().symbol_value(ptr, gv);
                let clif = repr_of(&global.ty)
                    .expect("global types are checked at declaration")
                    .clif(ptr)
                    .expect("globals are never void");
                self.builder
                    .ins()
                    .load(clif, MemFlagsData::trusted(), addr, 0)
            }
        }
    }

    fn store_global(&mut self, global: &GlobalInfo, value: Value) -> CodegenResult<()> {
        let gv = self.global_value(global.data_id);
        let ptr = self.pointer_ty();
        let addr = self.builder.ins().symbol_value(ptr, gv);
        self.builder
            .ins()
            .store(MemFlagsData::trusted(), value, addr, 0);
        Ok(())
    }

    /// Load a field or element whose declared type may be narrower than a
    /// register, widening it on the way in.
    fn load_at(&mut self, base: Value, offset: i32, ty: &Type) -> CodegenResult<Value> {
        let repr = repr_of(ty)?;
        let flags = MemFlagsData::trusted();
        Ok(match repr {
            Repr::Float => self.builder.ins().load(types::F64, flags, base, offset),
            Repr::Bool => self.builder.ins().load(types::I8, flags, base, offset),
            Repr::Ref => {
                let ptr = self.pointer_ty();
                self.builder.ins().load(ptr, flags, base, offset)
            }
            Repr::Int => match storage_size(ty) {
                8 => self.builder.ins().load(types::I64, flags, base, offset),
                4 => {
                    let narrow = self.builder.ins().load(types::I32, flags, base, offset);
                    self.extend_to_i64(narrow, ty)
                }
                2 => {
                    let narrow = self.builder.ins().load(types::I16, flags, base, offset);
                    self.extend_to_i64(narrow, ty)
                }
                _ => {
                    let narrow = self.builder.ins().load(types::I8, flags, base, offset);
                    self.extend_to_i64(narrow, ty)
                }
            },
            Repr::Void => return Err(CodegenError::internal("cannot load a value of type `void`")),
        })
    }

    fn store_at(&mut self, base: Value, offset: i32, ty: &Type, value: Value) -> CodegenResult<()> {
        let repr = repr_of(ty)?;
        let flags = MemFlagsData::trusted();
        let value = match repr {
            Repr::Int => match storage_size(ty) {
                8 => value,
                4 => self.builder.ins().ireduce(types::I32, value),
                2 => self.builder.ins().ireduce(types::I16, value),
                _ => self.builder.ins().ireduce(types::I8, value),
            },
            Repr::Void => {
                return Err(CodegenError::internal(
                    "cannot store a value of type `void`",
                ))
            }
            _ => value,
        };
        self.builder.ins().store(flags, value, base, offset);
        Ok(())
    }

    fn extend_to_i64(&mut self, narrow: Value, ty: &Type) -> Value {
        if is_unsigned(ty) {
            self.builder.ins().uextend(types::I64, narrow)
        } else {
            self.builder.ins().sextend(types::I64, narrow)
        }
    }

    /// Truncate an `i64` register value to the target integer type's storage
    /// width and widen it back according to the target's signedness.
    fn narrow_and_extend_int(&mut self, value: Value, to: &Type) -> Value {
        let narrow = match storage_size(to) {
            1 => self.builder.ins().ireduce(types::I8, value),
            2 => self.builder.ins().ireduce(types::I16, value),
            4 => self.builder.ins().ireduce(types::I32, value),
            _ => return value,
        };
        self.extend_to_i64(narrow, to)
    }

    /// Widen a register value into the uniform 8-byte cell used by arrays,
    /// enum payloads and channels.
    fn value_to_slot(&mut self, value: Value, ty: &Type) -> CodegenResult<Value> {
        Ok(match repr_of(ty)? {
            Repr::Int | Repr::Ref => value,
            Repr::Float => self
                .builder
                .ins()
                .bitcast(types::I64, MemFlagsData::new(), value),
            Repr::Bool => self.builder.ins().uextend(types::I64, value),
            Repr::Void => return Err(CodegenError::internal("cannot store a `void` in a slot")),
        })
    }

    /// The inverse of [`Self::value_to_slot`].
    fn slot_to_value(&mut self, slot: Value, ty: &Type) -> CodegenResult<Value> {
        Ok(match repr_of(ty)? {
            Repr::Int | Repr::Ref => slot,
            Repr::Float => self
                .builder
                .ins()
                .bitcast(types::F64, MemFlagsData::new(), slot),
            Repr::Bool => self.builder.ins().ireduce(types::I8, slot),
            Repr::Void => return Err(CodegenError::internal("cannot read a `void` from a slot")),
        })
    }

    /// Emit (and intern) a `LiraStr` in read-only data.
    ///
    /// String literals need no runtime construction: the whole object, header
    /// included, is laid out at compile time via [`Lowerer::ensure_string_data`].
    fn string_constant(&mut self, text: &str) -> CodegenResult<Value> {
        let data_id = self.l.ensure_string_data(text)?;
        let gv = self.global_value(data_id);
        let ptr = self.pointer_ty();
        Ok(self.builder.ins().symbol_value(ptr, gv))
    }
}

//! Lira Code Generator
//!
//! Generates bytecode from a type-checked AST.
//! See docs/lira/10-bytecode-format.md for output format.

mod calls;
mod closures;
mod dce;
mod emitter;
mod expr;
mod patterns;
mod stmt;

#[cfg(test)]
mod tests;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::ast::*;
use crate::checker::{CheckedProgram, Type};
use crate::collections::{HashMap, HashSet};
use crate::errors::CodegenError;
use crate::sema::SemanticTables;
use lira_core::bytecode::{Constant, DebugInfo};
use lira_core::opcode::Opcode;

pub(super) const REACTIVE_ALLOC_FN: &str = "__lira_reactive_alloc_id";
pub(super) const REACTIVE_TRACK_FN: &str = "__lira_reactive_track";
pub(super) const REACTIVE_NOTIFY_FN: &str = "__lira_reactive_notify";
pub(super) const REACTIVE_ID_FIELD: &str = "__reactive_id";

/// Table of syscall-based builtins: (function_name, syscall_number, required_arg_count).
/// Special builtins (print, chan, send, recv, close, fiber_yield, fiber_id, len, push, pop)
/// use custom opcodes and are handled as explicit match arms instead.
const SYSCALL_BUILTINS: &[(&str, u8, usize)] = &[
    // Time (syscalls 4-8, 130-135)
    ("time_ms", 4, 0),
    ("sleep", 5, 1),
    ("time_secs", 6, 0),
    ("time_micros", 7, 0),
    ("time_nanos", 8, 0),
    ("time_format_iso", 130, 1),
    ("time_format", 131, 2),
    ("time_parse_iso", 132, 1),
    ("time_timezone_offset", 133, 0),
    ("time_components", 134, 1),
    ("time_from_components", 135, 6),
    // File I/O (syscalls 10-16)
    ("file_open", 10, 2),
    ("file_read", 11, 2),
    ("file_write", 12, 2),
    ("file_close", 13, 1),
    ("file_exists", 14, 1),
    ("file_size", 15, 1),
    ("file_seek", 16, 3),
    // Environment (syscalls 20-21, 200-207)
    ("env_get", 20, 1),
    ("env_args", 21, 0),
    ("env_set", 200, 2),
    ("env_remove", 201, 1),
    ("env_all", 202, 0),
    ("env_keys", 203, 0),
    ("env_has", 204, 1),
    ("env_exe", 205, 0),
    ("env_temp_dir", 206, 0),
    ("env_home_dir", 207, 0),
    // String operations (syscalls 30-39)
    ("str_char_code", 30, 2),
    ("str_from_char_code", 31, 1),
    ("str_to_upper", 32, 1),
    ("str_to_lower", 33, 1),
    ("str_substring", 34, 3),
    ("str_index_of", 35, 2),
    ("str_split", 36, 2),
    ("str_trim", 37, 1),
    ("str_trim_start", 38, 1),
    ("str_trim_end", 39, 1),
    // Random (syscalls 40-41)
    ("random", 40, 0),
    ("random_int", 41, 2),
    // JSON (syscalls 50-52)
    ("json_parse", 50, 1),
    ("json_stringify", 51, 1),
    ("json_pretty", 52, 1),
    // Base64 (syscalls 60-63)
    ("base64_encode", 60, 1),
    ("base64_decode", 61, 1),
    ("base64_encode_url", 62, 1),
    ("base64_decode_url", 63, 1),
    // Crypto (syscalls 70-73)
    ("md5", 70, 1),
    ("sha1", 71, 1),
    ("sha256", 72, 1),
    ("sha512", 73, 1),
    // TCP networking (syscalls 80-84)
    ("tcp_connect", 80, 2),
    ("tcp_write", 81, 2),
    ("tcp_read", 82, 2),
    ("tcp_close", 83, 1),
    ("dns_lookup", 84, 1),
    // OS (syscalls 90-101)
    ("getcwd", 90, 0),
    ("chdir", 91, 1),
    ("mkdir", 92, 1),
    ("mkdir_all", 93, 1),
    ("rmdir", 94, 1),
    ("remove", 95, 1),
    ("remove_all", 96, 1),
    ("listdir", 97, 1),
    ("is_dir", 98, 1),
    ("is_file", 99, 1),
    ("rename", 100, 2),
    ("copy", 101, 2),
    // URL encoding (syscalls 110-111)
    ("url_encode", 110, 1),
    ("url_decode", 111, 1),
    // HTTP (syscalls 120-122)
    ("http_get", 120, 1),
    ("http_post", 121, 3),
    ("http_request", 122, 4),
    // Math (syscalls 140-163)
    ("sqrt", 140, 1),
    ("pow", 141, 2),
    ("exp", 142, 1),
    ("ln", 143, 1),
    ("log10", 144, 1),
    ("log2", 145, 1),
    ("sin", 146, 1),
    ("cos", 147, 1),
    ("tan", 148, 1),
    ("asin", 149, 1),
    ("acos", 150, 1),
    ("atan", 151, 1),
    ("atan2", 152, 2),
    ("sinh", 153, 1),
    ("cosh", 154, 1),
    ("tanh", 155, 1),
    ("floor", 156, 1),
    ("ceil", 157, 1),
    ("round", 158, 1),
    ("trunc", 159, 1),
    ("is_nan", 160, 1),
    ("is_infinite", 161, 1),
    ("is_finite", 162, 1),
    ("abs", 163, 1),
    // Regex (syscalls 170-177)
    ("regex_match", 170, 2),
    ("regex_find", 171, 2),
    ("regex_find_all", 172, 2),
    ("regex_replace", 173, 3),
    ("regex_replace_all", 174, 3),
    ("regex_split", 175, 2),
    ("regex_captures", 176, 2),
    ("regex_is_valid", 177, 1),
    // UUID (syscalls 190-193)
    ("uuid_v4", 190, 0),
    ("uuid_v7", 191, 0),
    ("uuid_is_valid", 192, 1),
    ("uuid_nil", 193, 0),
];

/// A single slot in a closure or top-level function's capture environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CaptureBinding {
    /// A lexical variable captured from an enclosing scope. When
    /// `is_global_cell` is true, the capture slot holds a root mutable
    /// one-element array cell rather than a plain value.
    Lexical { name: String, is_global_cell: bool },
    /// A root mutable cell forwarded purely to satisfy
    /// `function_global_captures` for unshadowed top-level function references
    /// inside this frame. Kept distinct from `Lexical` so a local, parameter,
    /// or lexical capture shadowing the same name never collides with the
    /// global cell needed by called functions.
    GlobalCell(String),
}

/// Saved per-function/method codegen frame state.
struct FrameState {
    locals: Vec<HashMap<String, u16>>,
    local_types: Vec<HashMap<String, String>>,
    next_local: u16,
    captures: Vec<CaptureBinding>,
    main_scope: bool,
    current_return_type: Option<Type>,
}

/// Code generator
pub struct CodeGenerator {
    /// Constant pool
    constants: Vec<Constant>,
    /// Constant lookup for deduplication
    constant_map: HashMap<ConstantKey, u16>,
    /// Generated bytecode
    code: Vec<u8>,
    /// Pending function reference patches: (constant_index, function_name)
    pending_func_patches: Vec<(u16, String)>,
    /// Pending closure target patches: (code offset operand, function name).
    pending_closure_patches: Vec<(usize, String)>,
    /// Function table
    functions: Vec<FunctionInfo>,
    /// External host function declarations: Lira name -> host symbol metadata.
    extern_fns: HashMap<String, ExternFnInfo>,
    /// Current function being compiled
    #[allow(dead_code)]
    current_function: Option<usize>,
    /// Local variable slots per scope
    locals: Vec<HashMap<String, u16>>,
    /// Local variable types per scope (for method dispatch)
    local_types: Vec<HashMap<String, String>>,
    /// Next local slot
    next_local: u16,
    /// Current scope depth (for debug symbols)
    scope_depth: u16,
    /// Loop context for break/continue
    loop_stack: Vec<LoopContext>,
    /// Errors during code generation
    errors: Vec<CodegenError>,
    /// Debug information
    debug_info: DebugInfo,
    /// Struct method table: struct_name -> method_name -> code_offset.
    /// Also holds each class's OWN methods (inherited methods are resolved by
    /// walking `class_parents` at instance-construction time).
    struct_methods: HashMap<String, HashMap<String, usize>>,
    /// Type method function names: owner_name -> method_name -> mangled_fn_name.
    /// Populated during Pass 1 for all `struct`, `class`, and `impl` blocks so
    /// capture analysis and `StructLiteral` method attachment know every method's
    /// mangled function name before any bodies are emitted.
    type_method_fns: HashMap<String, HashMap<String, String>>,
    /// Current class being compiled (None if not inside a class method)
    current_class_name: Option<String>,
    /// Class inheritance edges: class_name -> parent class name (if any). Used to
    /// resolve the full method set (own + inherited, child overrides win) when a
    /// class instance is constructed. Only classes appear here.
    class_parents: HashMap<String, Option<String>>,
    /// Captured variables and forwarded global cells for the current closure
    /// or top-level function (slot index = capture index).
    captures: Vec<CaptureBinding>,
    /// Mutable variables declared in the root program scope. They are lowered
    /// to one-element arrays so closures can retain a live reference while the
    /// root code continues to assign the variable.
    global_mutables: HashSet<String>,
    /// Whether code generation is currently emitting root program statements.
    /// Lambda bodies temporarily clear this so a local shadowing a global name
    /// is not mistaken for the global cell.
    main_scope: bool,
    /// Root mutable cells captured by free-function/method bodies. Functions
    /// are emitted as closures at call sites when this list is non-empty so
    /// their code can access the shared root cell through `LoadCapture`.
    function_global_captures: HashMap<String, Vec<String>>,
    /// Function default parameter values: fn_name -> [(param_index, default_expr)]
    function_defaults: FunctionDefaults,
    /// Function parameter names (in declaration order): fn_name -> [param_name, ...].
    /// Used to reorder named arguments at call sites into positional order.
    function_param_names: HashMap<String, Vec<String>>,
    /// Source parameters for methods, keyed by their bytecode function name.
    /// Spawn lowering uses the declarations to stage named/default arguments
    /// in the parent before creating the child closure.
    method_params: HashMap<String, Vec<Parameter>>,
    /// Module-level constants: name -> constant pool index
    module_consts: HashMap<String, u16>,
    /// Impl methods for all types: type_name -> {method_name -> mangled_function_name}
    impl_methods: HashMap<String, HashMap<String, String>>,
    /// Source aliases normalized before registering impl method keys.
    type_aliases: HashMap<String, String>,
    /// Semantic tables produced by the type checker (authoritative expression types).
    sema: SemanticTables,
    /// Byte offset of the `Call` opcode byte when the last emitted instruction
    /// was a `Call`; cleared by any other opcode emission. Lets the tail-call
    /// rewrite in `return` statements identify the trailing call exactly —
    /// scanning raw bytes is unsound because operand bytes (constant indices,
    /// jump offsets) can collide with the `Call` opcode value.
    trailing_call: Option<usize>,
    /// Interface declarations are retained for witness emission and for
    /// applying the interface's (rather than the implementation's) defaults.
    interface_methods: HashMap<String, Vec<InterfaceMethodSpec>>,
    current_return_type: Option<Type>,
    expected_expression_type: Option<Type>,
}

/// Key for constant deduplication
#[derive(Hash, Eq, PartialEq)]
enum ConstantKey {
    Int(i64),
    Float(u64), // bits
    String(String),
    Bool(bool),
    Function(usize),
}

/// Function information
struct FunctionInfo {
    name: String,
    code_offset: usize,
    param_count: u8,
    local_count: u16,
}

/// External host function information for `Opcode::CallHost` lowering
struct ExternFnInfo {
    host_name: String,
    param_count: u8,
    /// Code offset of the lazily-emitted synthetic thunk when referenced as a
    /// first-class function value.
    thunk_offset: Option<usize>,
}

#[derive(Clone)]
struct InterfaceMethodSpec {
    name: String,
    params: Vec<Parameter>,
    return_type: Option<TypeExpr>,
}

/// Function parameter defaults: fn_name -> vec of (param_index, default_expr)
type FunctionDefaults = HashMap<String, Vec<(usize, Expression)>>;

/// Loop context for break/continue
struct LoopContext {
    #[allow(dead_code)]
    start_offset: usize,
    continue_target: Option<usize>, // None = use patches; Some(x) = direct jump to x
    break_patches: Vec<usize>,
    continue_patches: Vec<usize>,
}

impl CodeGenerator {
    pub fn new() -> Self {
        Self {
            constants: Vec::new(),
            constant_map: HashMap::new(),
            code: Vec::new(),
            pending_func_patches: Vec::new(),
            pending_closure_patches: Vec::new(),
            functions: Vec::new(),
            extern_fns: HashMap::new(),
            current_function: None,
            locals: vec![HashMap::new()],
            local_types: vec![HashMap::new()],
            next_local: 0,
            scope_depth: 0,
            loop_stack: Vec::new(),
            errors: Vec::new(),
            debug_info: DebugInfo::new(),
            struct_methods: HashMap::new(),
            type_method_fns: HashMap::new(),
            current_class_name: None,
            class_parents: HashMap::new(),
            captures: Vec::new(),
            global_mutables: HashSet::new(),
            main_scope: false,
            function_global_captures: HashMap::new(),
            function_defaults: HashMap::new(),
            function_param_names: HashMap::new(),
            method_params: HashMap::new(),
            module_consts: HashMap::new(),
            impl_methods: HashMap::new(),
            type_aliases: HashMap::new(),
            sema: SemanticTables::new(),
            trailing_call: None,
            interface_methods: HashMap::new(),
            current_return_type: None,
            expected_expression_type: None,
        }
    }

    /// Set source file name for debug info
    pub fn set_source_file(&mut self, filename: &str) {
        self.debug_info.source_file = Some(filename.to_string());
    }

    /// Record line info for a range of bytecode
    fn record_line_info(&mut self, start_offset: usize, line: u32, column: u32) {
        let end_offset = self.current_offset() as u32;
        if end_offset > start_offset as u32 {
            self.debug_info
                .add_line(start_offset as u32, end_offset, line, column);
        }
    }

    /// Generate bytecode from a type-checked program
    pub fn generate(&mut self, program: &CheckedProgram) -> Result<Vec<u8>, String> {
        // Prune unreachable declarations from imported modules while keeping
        // every root-file statement unconditionally.
        let live_statements =
            dce::eliminate_dead_imports(&program.program.statements, &program.sema);

        // Adopt the checker's semantic tables as the authoritative source of
        // expression types for method dispatch.
        self.sema = program.sema.clone();
        self.interface_methods.clear();
        for &stmt in &live_statements {
            if let StatementKind::InterfaceDecl { name, methods } = &stmt.kind {
                self.interface_methods.insert(
                    name.clone(),
                    methods
                        .iter()
                        .map(|method| InterfaceMethodSpec {
                            name: method.name.clone(),
                            params: method.params.clone(),
                            return_type: method.return_type.clone(),
                        })
                        .collect(),
                );
            }
        }
        self.type_aliases.clear();
        for &stmt in &live_statements {
            if let StatementKind::TypeAlias { name, type_expr } = &stmt.kind {
                self.type_aliases
                    .insert(name.clone(), self.type_expr_to_string(type_expr));
            }
        }

        // Root-scope mutable bindings have to remain live for closures. Record
        // them before emitting any code so a lambda can capture the cell even
        // when its body is generated after the declaration.
        self.global_mutables.clear();
        for &stmt in &live_statements {
            if let StatementKind::VarDecl {
                pattern,
                mutable: true,
                ..
            } = &stmt.kind
            {
                if let PatternKind::Variable(name) = &pattern.kind {
                    self.global_mutables.insert(name.clone());
                }
            }
        }
        // First pass: collect functions (but don't generate code yet)
        for &stmt in &live_statements {
            match &stmt.kind {
                StatementKind::FnDecl { name, params, .. } => {
                    self.functions.push(FunctionInfo {
                        name: name.clone(),
                        code_offset: 0, // Will be set when generating
                        param_count: params.len() as u8,
                        local_count: 0,
                    });
                    // Collect default parameter values
                    let defaults: Vec<(usize, Expression)> = params
                        .iter()
                        .enumerate()
                        .filter_map(|(i, p)| p.default.clone().map(|d| (i, d)))
                        .collect();
                    if !defaults.is_empty() {
                        self.function_defaults.insert(name.clone(), defaults);
                    }
                    // Record parameter names so named arguments can be reordered
                    // into positional order at call sites.
                    self.function_param_names.insert(
                        name.clone(),
                        params.iter().map(|p| p.name.clone()).collect(),
                    );
                }
                StatementKind::ExternFn {
                    name,
                    host_name,
                    params,
                    ..
                } => {
                    let Ok(param_count) = u8::try_from(params.len()) else {
                        self.errors.push(CodegenError::GenericError {
                            message: format!(
                                "Extern function '{}' has too many parameters: {} (maximum is {})",
                                name,
                                params.len(),
                                u8::MAX
                            ),
                        });
                        continue;
                    };
                    self.extern_fns.insert(
                        name.clone(),
                        ExternFnInfo {
                            host_name: host_name.clone(),
                            param_count,
                            thunk_offset: None,
                        },
                    );
                    let defaults: Vec<(usize, Expression)> = params
                        .iter()
                        .enumerate()
                        .filter_map(|(i, p)| p.default.clone().map(|d| (i, d)))
                        .collect();
                    if !defaults.is_empty() {
                        self.function_defaults.insert(name.clone(), defaults);
                    }
                    self.function_param_names.insert(
                        name.clone(),
                        params.iter().map(|p| p.name.clone()).collect(),
                    );
                }
                StatementKind::ImplDecl {
                    type_name, methods, ..
                } => {
                    let owner = self.canonical_impl_owner(type_name);
                    // Collect impl methods with mangled names
                    for method in methods {
                        if let StatementKind::FnDecl { name, params, .. } = &method.kind {
                            let mangled_name = format!("{}_{}", owner, name);
                            self.method_params
                                .insert(mangled_name.clone(), params.clone());
                            self.functions.push(FunctionInfo {
                                name: mangled_name.clone(),
                                code_offset: 0,
                                param_count: params.len() as u8,
                                local_count: 0,
                            });
                            // Track all impl methods for method call dispatch
                            self.impl_methods
                                .entry(owner.clone())
                                .or_default()
                                .insert(name.clone(), mangled_name.clone());
                            self.type_method_fns
                                .entry(owner.clone())
                                .or_default()
                                .insert(name.clone(), mangled_name);
                        }
                    }
                }
                StatementKind::StructDecl { name, methods, .. } => {
                    for method in methods {
                        if let StatementKind::FnDecl {
                            name: method_name,
                            params,
                            ..
                        } = &method.kind
                        {
                            let mangled_name = format!("{}_{}", name, method_name);
                            self.method_params
                                .insert(mangled_name.clone(), params.clone());
                            if !self.functions.iter().any(|f| f.name == mangled_name) {
                                self.functions.push(FunctionInfo {
                                    name: mangled_name.clone(),
                                    code_offset: 0,
                                    param_count: params.len() as u8,
                                    local_count: 0,
                                });
                            }
                            self.type_method_fns
                                .entry(name.clone())
                                .or_default()
                                .insert(method_name.clone(), mangled_name);
                        }
                    }
                }
                StatementKind::ClassDecl {
                    name,
                    parent,
                    methods,
                    ..
                } => {
                    // Record the inheritance edge so a class instance can be
                    // given its full (own + inherited) method set at
                    // construction. Method bodies are generated in the second
                    // pass, mirroring `StructDecl`.
                    self.class_parents.insert(name.clone(), parent.clone());
                    for method in methods {
                        if let StatementKind::FnDecl {
                            name: method_name,
                            params,
                            ..
                        } = &method.kind
                        {
                            let mangled_name = format!("{}_{}", name, method_name);
                            self.method_params
                                .insert(mangled_name.clone(), params.clone());
                            if !self.functions.iter().any(|f| f.name == mangled_name) {
                                self.functions.push(FunctionInfo {
                                    name: mangled_name.clone(),
                                    code_offset: 0,
                                    param_count: params.len() as u8,
                                    local_count: 0,
                                });
                            }
                            self.type_method_fns
                                .entry(name.clone())
                                .or_default()
                                .insert(method_name.clone(), mangled_name);
                        }
                    }
                }
                StatementKind::ConstDecl {
                    name, initializer, ..
                } => {
                    // Collect module-level constants
                    // Only literal values are supported for module-level consts
                    if let Some(const_idx) = self.eval_const_expr(initializer) {
                        self.module_consts.insert(name.clone(), const_idx);
                    }
                }
                _ => {}
            }
        }

        self.function_global_captures.clear();
        let mut direct_function_refs: HashMap<String, Vec<String>> = HashMap::new();
        for &stmt in &live_statements {
            match &stmt.kind {
                StatementKind::FnDecl {
                    name, params, body, ..
                } => {
                    let (captures, function_refs) =
                        self.collect_function_body_refs(params, body, None);
                    self.function_global_captures.insert(name.clone(), captures);
                    direct_function_refs.insert(name.clone(), function_refs);
                }
                StatementKind::ImplDecl {
                    type_name, methods, ..
                } => {
                    let owner = self.canonical_impl_owner(type_name);
                    let current_class = self
                        .class_parents
                        .contains_key(&owner)
                        .then_some(owner.as_str());
                    for method in methods {
                        if let StatementKind::FnDecl {
                            name: method_name,
                            params,
                            body,
                            ..
                        } = &method.kind
                        {
                            let mangled_name = format!("{}_{}", owner, method_name);
                            let (captures, function_refs) =
                                self.collect_function_body_refs(params, body, current_class);
                            self.function_global_captures
                                .insert(mangled_name.clone(), captures);
                            direct_function_refs.insert(mangled_name, function_refs);
                        }
                    }
                }
                StatementKind::StructDecl { name, methods, .. } => {
                    for method in methods {
                        if let StatementKind::FnDecl {
                            name: method_name,
                            params,
                            body,
                            ..
                        } = &method.kind
                        {
                            let mangled_name = format!("{}_{}", name, method_name);
                            let (captures, function_refs) =
                                self.collect_function_body_refs(params, body, None);
                            self.function_global_captures
                                .insert(mangled_name.clone(), captures);
                            direct_function_refs.insert(mangled_name, function_refs);
                        }
                    }
                }
                StatementKind::ClassDecl { name, methods, .. } => {
                    for method in methods {
                        if let StatementKind::FnDecl {
                            name: method_name,
                            params,
                            body,
                            ..
                        } = &method.kind
                        {
                            let mangled_name = format!("{}_{}", name, method_name);
                            let (captures, function_refs) =
                                self.collect_function_body_refs(params, body, Some(name.as_str()));
                            self.function_global_captures
                                .insert(mangled_name.clone(), captures);
                            direct_function_refs.insert(mangled_name, function_refs);
                        }
                    }
                }
                _ => {}
            }
        }

        // A function may call a helper whose body reads a root mutable. The
        // caller must capture that cell too, so construct the transitive
        // capture set before emitting any function bodies.
        let mut changed = true;
        while changed {
            changed = false;
            for function in &self.functions {
                let refs = direct_function_refs
                    .get(&function.name)
                    .cloned()
                    .unwrap_or_default();
                let inherited: Vec<String> = refs
                    .iter()
                    .flat_map(|reference| {
                        self.function_global_captures
                            .get(reference)
                            .into_iter()
                            .flatten()
                            .cloned()
                    })
                    .collect();
                let captures = self
                    .function_global_captures
                    .entry(function.name.clone())
                    .or_default();
                for capture in inherited {
                    if !captures.contains(&capture) {
                        captures.push(capture);
                        changed = true;
                    }
                }
            }
        }

        // Emit a jump instruction at the start to skip over functions
        // We'll patch this after generating functions
        self.emit_opcode(Opcode::Jump);
        let main_jump_offset = self.current_offset();
        self.emit_i32(0); // Placeholder - will be patched

        // Second pass, part A: generate all TYPE method bodies (struct/impl/
        // class) before any free-function bodies. This ensures `struct_methods`
        // is fully populated (with real code offsets) before a function body
        // that constructs an instance is generated — otherwise a function
        // declared textually before its type (e.g. `fn main()` above the
        // classes it uses) would attach no methods and every call on such an
        // instance would fail at runtime with "Cannot call null". Free-function
        // forward references are resolved separately via `pending_func_patches`,
        // so deferring them here is safe.
        for &stmt in &live_statements {
            match &stmt.kind {
                StatementKind::StructDecl { .. }
                | StatementKind::ImplDecl { .. }
                | StatementKind::ClassDecl { .. } => {
                    self.generate_statement(stmt);
                }
                _ => {}
            }
        }

        // Second pass, part B: generate free-function bodies.
        for &stmt in &live_statements {
            if let StatementKind::FnDecl { .. } = &stmt.kind {
                self.generate_statement(stmt);
            }
        }

        // Patch the jump to skip to main code
        let main_start = self.current_offset();
        self.patch_jump(main_jump_offset, main_start);

        // Patch function references that were added before the function was generated
        for (const_idx, func_name) in core::mem::take(&mut self.pending_func_patches) {
            if let Some(func) = self.functions.iter().find(|f| f.name == func_name) {
                if func.code_offset != 0 {
                    self.constants[const_idx as usize] = Constant::Function(func.code_offset);
                }
            }
        }
        for (operand_offset, func_name) in core::mem::take(&mut self.pending_closure_patches) {
            if let Some(func) = self.functions.iter().find(|f| f.name == func_name) {
                match u32::try_from(func.code_offset) {
                    Ok(offset) => {
                        self.code[operand_offset..operand_offset + 4]
                            .copy_from_slice(&offset.to_le_bytes());
                    }
                    Err(_) => {
                        self.errors.push(CodegenError::GenericError {
                            message: format!(
                                "function closure '{}' code offset {} exceeds the bytecode limit of {}",
                                func_name,
                                func.code_offset,
                                u32::MAX
                            ),
                        });
                    }
                }
            }
        }

        // Third pass: generate main code (non-function statements)
        self.main_scope = true;
        for &stmt in &live_statements {
            if !matches!(
                &stmt.kind,
                StatementKind::FnDecl { .. }
                    | StatementKind::ExternFn { .. }
                    | StatementKind::StructDecl { .. }
                    | StatementKind::ImplDecl { .. }
                    | StatementKind::ClassDecl { .. }
            ) {
                self.generate_statement(stmt);
            }
        }

        // Auto-invoke main() as the entry point — but only if the top level
        // doesn't already call it. Writing `fn main() { ... }` followed by an
        // explicit `main()` is a common Rust/C habit; without this guard the
        // explicit call (emitted in the third pass above) plus the auto-invoke
        // would run main twice and silently double all output.
        // Keep `main_scope` active so `emit_function_reference("main")` can
        // bind root global mutable cells captured transitively by `main()`.
        let top_level_calls_main = live_statements.iter().any(|stmt| {
            let StatementKind::Expression(expr) = &stmt.kind else {
                return false;
            };
            let ExpressionKind::Call { callee, args, .. } = &expr.kind else {
                return false;
            };
            args.is_empty()
                && matches!(&callee.kind, ExpressionKind::Identifier(name) if name == "main")
        });
        if !top_level_calls_main {
            if let Some(main_func) = self.functions.iter().find(|f| f.name == "main") {
                if main_func.param_count == 0 {
                    self.emit_function_reference("main");
                    self.emit_opcode(Opcode::Call);
                    self.emit_u8(0); // No arguments
                    self.emit_opcode(Opcode::Pop); // Discard return value
                }
            }
        }
        self.main_scope = false;

        // Add halt at end
        self.emit_opcode(Opcode::Halt);

        if !self.errors.is_empty() {
            return Err(self
                .errors
                .iter()
                .map(CodegenError::message)
                .collect::<Vec<_>>()
                .join("\n"));
        }

        // Build final bytecode
        Ok(self.build_bytecode())
    }
}

impl Default for CodeGenerator {
    fn default() -> Self {
        Self::new()
    }
}

/// Generate bytecode from a type-checked program
pub fn generate(program: &CheckedProgram) -> Result<Vec<u8>, String> {
    let mut generator = CodeGenerator::new();
    generator.generate(program)
}

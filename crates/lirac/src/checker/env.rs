//! Type environment: symbol scopes, type definitions, impls, and trait registries.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::Type;
use crate::ast::Span;
use crate::collections::{HashMap, HashSet};
use crate::errors::CheckerError;
use crate::ids::SymbolId;

/// Symbol table entry
#[derive(Debug, Clone)]
pub struct Symbol {
    /// Stable identity for this binding, used to group references across uses
    /// and scopes. Assigned by [`TypeEnv::define`].
    pub id: SymbolId,
    pub name: String,
    pub ty: Type,
    pub mutable: bool,
    pub kind: SymbolKind,
}

#[derive(Debug, Clone)]
pub enum SymbolKind {
    Variable,
    Function,
    Parameter,
    Field,
    Class,
    Struct,
    Enum,
    Interface,
    TypeAlias,
}

/// Method signature for impl blocks
#[derive(Debug, Clone)]
pub struct ImplMethod {
    pub name: String,
    pub params: Vec<(String, Type)>, // (param_name, param_type)
    pub return_type: Type,
    pub has_self: bool,
    /// Number of leading parameters a caller must supply, including `self`
    /// when present. Impl methods retain this separately because their compact
    /// semantic representation otherwise drops default expressions.
    pub required_params: usize,
    /// Per-slot default availability, parallel to `params`. Structural
    /// interface compatibility must preserve every call shape promised by an
    /// interface, including named omissions in the middle of the list.
    pub default_params: Vec<bool>,
}

/// Type environment / scope
pub struct TypeEnv {
    scopes: Vec<HashMap<String, Symbol>>,
    pub(super) type_defs: HashMap<String, TypeDef>,
    impl_methods: HashMap<String, Vec<ImplMethod>>, // type_name -> methods
    /// Receiver metadata for methods declared inline in structs/classes.
    /// TypeDef method signatures retain the parameter types but not the
    /// parameter names, so call checking keeps this small side table to
    /// distinguish `Type.static_method(...)` from `value.method(...)`.
    declared_method_receivers: HashMap<(String, String), bool>,
    /// Per-parameter default masks for inline class/struct methods. Unlike
    /// free functions, methods can be inherited, so these are keyed by owner
    /// and method name rather than by the (possibly colliding) method name.
    declared_method_defaults: HashMap<(String, String), Vec<bool>>,
    /// Parameter names for inline class/struct methods. TypeDef stores erased
    /// function types, so call checking keeps the source names separately for
    /// named-argument binding.
    declared_method_param_names: HashMap<(String, String), Vec<String>>,
    trait_defs: HashMap<String, Vec<ImplMethod>>, // trait_name -> required methods
    trait_impls: HashMap<(String, String), Vec<ImplMethod>>, // (trait_name, type_name) -> impl
    /// Maps generic function names to their type parameter names
    generic_functions: HashMap<String, Vec<String>>, // fn_name -> [T, U, ...]
    /// Declared type parameters of user-defined generic aggregates.
    generic_type_params: HashMap<String, Vec<String>>, // type_name -> [T, U, ...]
    /// Type parameters introduced by an impl method itself (excluding the
    /// surrounding generic owner's parameters).
    generic_method_params: HashMap<(String, String), Vec<String>>,
    /// Maps function names to their declared parameter names (in declaration
    /// order). Used to resolve and reorder named arguments at call sites.
    fn_param_names: HashMap<String, Vec<String>>, // fn_name -> [param_name, ...]
    /// Maps function names to a per-parameter flag indicating whether that
    /// parameter has a default value (parallel to `fn_param_names`). Used so
    /// named-argument resolution can tell whether a skipped slot is allowed
    /// (defaulted) or a genuinely missing required parameter.
    fn_param_defaults: HashMap<String, Vec<bool>>, // fn_name -> [has_default, ...]
    next_type_var: u32,
    structured_errors: Vec<CheckerError>,
    /// Counter for minting unique [`SymbolId`]s for every binding defined in
    /// this environment (including builtins).
    next_symbol_id: u32,
}

/// Type definition for user-defined types
#[derive(Debug, Clone)]
pub struct TypeDef {
    pub name: String,
    pub kind: TypeDefKind,
}

#[derive(Debug, Clone)]
pub enum TypeDefKind {
    Class {
        parent: Option<String>,
        interfaces: Vec<String>,
        fields: Vec<(String, Type, bool)>, // name, type, is_public
        methods: Vec<(String, Type, bool)>,
    },
    Struct {
        fields: Vec<(String, Type, bool)>,
        methods: Vec<(String, Type, bool)>,
    },
    Enum {
        variants: Vec<(String, Vec<Type>)>,
    },
    Interface {
        methods: Vec<(String, Type)>,
    },
    Alias(Type),
}

impl TypeEnv {
    pub fn new() -> Self {
        let mut env = Self {
            scopes: vec![HashMap::new()],
            type_defs: HashMap::new(),
            impl_methods: HashMap::new(),
            declared_method_receivers: HashMap::new(),
            declared_method_defaults: HashMap::new(),
            declared_method_param_names: HashMap::new(),
            trait_defs: HashMap::new(),
            trait_impls: HashMap::new(),
            generic_functions: HashMap::new(),
            generic_type_params: HashMap::new(),
            generic_method_params: HashMap::new(),
            fn_param_names: HashMap::new(),
            fn_param_defaults: HashMap::new(),
            next_type_var: 0,
            structured_errors: Vec::new(),
            next_symbol_id: 0,
        };

        // Add built-in types
        for (name, ty) in [
            ("int", Type::Int),
            ("float", Type::Float),
            ("bool", Type::Bool),
            ("string", Type::String),
            ("char", Type::Char),
            ("void", Type::Void),
        ] {
            env.type_defs.insert(
                name.to_string(),
                TypeDef {
                    name: name.to_string(),
                    kind: TypeDefKind::Alias(ty),
                },
            );
        }

        // Add Result as a built-in enum-like type with Ok and Err variants
        // Result::Ok(value) and Result::Err(error) are the constructors
        env.type_defs.insert(
            "Result".to_string(),
            TypeDef {
                name: "Result".to_string(),
                kind: TypeDefKind::Enum {
                    variants: vec![
                        ("Ok".to_string(), vec![Type::Any]),
                        ("Err".to_string(), vec![Type::Any]),
                    ],
                },
            },
        );

        let mut reg = |name: &str, params: Vec<Type>, ret: Type, required: usize| {
            env.define(Symbol {
                id: SymbolId(0), // assigned by `define`
                name: name.to_string(),
                ty: Type::Function {
                    params,
                    return_type: Box::new(ret),
                    required_params: required,
                },
                mutable: false,
                kind: SymbolKind::Function,
            });
        };

        // Core built-in functions
        reg("print", vec![Type::Any], Type::Void, 1);
        reg("println", vec![Type::Any], Type::Void, 1);
        reg("assert", vec![Type::Bool], Type::Void, 1);

        // Channel built-in functions. `chan` has one optional capacity and
        // returns an unrefined channel whose element type is learned by its
        // first direct-bound send.
        let unknown_channel = || Type::Channel(Box::new(Type::Unknown));
        reg("chan", vec![Type::Int], unknown_channel(), 0);
        reg("send", vec![unknown_channel(), Type::Any], Type::Void, 2);
        reg("recv", vec![unknown_channel()], Type::Any, 1);
        reg("close", vec![unknown_channel()], Type::Void, 1);

        // Fiber built-in functions
        reg("fiber_yield", vec![], Type::Void, 0);
        reg("fiber_id", vec![], Type::Int, 0);

        // Memory management built-in functions
        // `collect()` forces a garbage collection of cyclic heap values.
        reg("collect", vec![], Type::Void, 0);

        // Array built-in functions
        reg("len", vec![Type::Any], Type::Int, 1);
        reg("push", vec![Type::Any, Type::Any], Type::Void, 2);
        reg("pop", vec![Type::Any], Type::Any, 1);

        // ================================================================
        // File I/O built-in functions
        // ================================================================
        reg("file_open", vec![Type::String, Type::Int], Type::Int, 2);
        reg("file_read", vec![Type::Int, Type::Int], Type::String, 2);
        reg("file_write", vec![Type::Int, Type::String], Type::Int, 2);
        reg("file_close", vec![Type::Int], Type::Bool, 1);
        reg("file_exists", vec![Type::String], Type::Bool, 1);
        reg("file_size", vec![Type::String], Type::Int, 1);
        reg(
            "file_seek",
            vec![Type::Int, Type::Int, Type::Int],
            Type::Int,
            3,
        );

        // ================================================================
        // Environment built-in functions
        // ================================================================
        reg(
            "env_get",
            vec![Type::String],
            Type::Optional(Box::new(Type::String)),
            1,
        );
        reg("env_args", vec![], Type::Array(Box::new(Type::String)), 0);
        reg("env_set", vec![Type::String, Type::String], Type::Bool, 2);
        reg("env_remove", vec![Type::String], Type::Bool, 1);
        reg("env_all", vec![], Type::Array(Box::new(Type::String)), 0);
        reg("env_keys", vec![], Type::Array(Box::new(Type::String)), 0);
        reg("env_has", vec![Type::String], Type::Bool, 1);
        reg("env_exe", vec![], Type::String, 0);
        reg("env_temp_dir", vec![], Type::String, 0);
        reg("env_home_dir", vec![], Type::String, 0);

        // ================================================================
        // Time built-in functions
        // ================================================================
        reg("time_ms", vec![], Type::Int, 0);
        reg("sleep", vec![Type::Int], Type::Void, 1);
        reg("time_secs", vec![], Type::Int, 0);
        reg("time_micros", vec![], Type::Int, 0);
        reg("time_nanos", vec![], Type::Int, 0);
        reg("time_format_iso", vec![Type::Int], Type::String, 1);
        reg(
            "time_format",
            vec![Type::Int, Type::String],
            Type::String,
            2,
        );
        reg("time_parse_iso", vec![Type::String], Type::Int, 1);
        reg("time_timezone_offset", vec![], Type::Int, 0);
        reg(
            "time_components",
            vec![Type::Int],
            Type::Array(Box::new(Type::Int)),
            1,
        );
        reg(
            "time_from_components",
            vec![
                Type::Int,
                Type::Int,
                Type::Int,
                Type::Int,
                Type::Int,
                Type::Int,
            ],
            Type::Int,
            6,
        );

        // ================================================================
        // String operation built-in functions
        // ================================================================
        reg("str_char_code", vec![Type::String, Type::Int], Type::Int, 2);
        reg("str_from_char_code", vec![Type::Int], Type::String, 1);
        reg("str_to_upper", vec![Type::String], Type::String, 1);
        reg("str_to_lower", vec![Type::String], Type::String, 1);
        reg(
            "str_substring",
            vec![Type::String, Type::Int, Type::Int],
            Type::String,
            3,
        );
        reg(
            "str_index_of",
            vec![Type::String, Type::String],
            Type::Int,
            2,
        );
        reg(
            "str_split",
            vec![Type::String, Type::String],
            Type::Array(Box::new(Type::String)),
            2,
        );
        reg("str_trim", vec![Type::String], Type::String, 1);
        reg("str_trim_start", vec![Type::String], Type::String, 1);
        reg("str_trim_end", vec![Type::String], Type::String, 1);

        // ================================================================
        // Random number generation built-in functions
        // ================================================================
        reg("random", vec![], Type::Float, 0);
        reg("random_int", vec![Type::Int, Type::Int], Type::Int, 2);

        // ================================================================
        // Base64 encoding/decoding built-in functions
        // ================================================================
        reg("base64_encode", vec![Type::String], Type::String, 1);
        reg("base64_decode", vec![Type::String], Type::String, 1);
        reg("base64_encode_url", vec![Type::String], Type::String, 1);
        reg("base64_decode_url", vec![Type::String], Type::String, 1);

        // ================================================================
        // URL encoding/decoding built-in functions
        // ================================================================
        reg("url_encode", vec![Type::String], Type::String, 1);
        reg("url_decode", vec![Type::String], Type::String, 1);

        // ================================================================
        // HTTP Client built-in functions
        // ================================================================
        reg(
            "http_get",
            vec![Type::String],
            Type::Tuple(vec![Type::Int, Type::String]),
            1,
        );
        reg(
            "http_post",
            vec![Type::String, Type::String, Type::String],
            Type::Tuple(vec![Type::Int, Type::String]),
            3,
        );
        reg(
            "http_request",
            vec![Type::String, Type::String, Type::String, Type::String],
            Type::Tuple(vec![Type::Int, Type::String]),
            4,
        );

        // ================================================================
        // Cryptographic hash built-in functions
        // ================================================================
        reg("md5", vec![Type::String], Type::String, 1);
        reg("sha1", vec![Type::String], Type::String, 1);
        reg("sha256", vec![Type::String], Type::String, 1);
        reg("sha512", vec![Type::String], Type::String, 1);

        // ================================================================
        // JSON built-in functions
        // ================================================================
        reg("json_parse", vec![Type::String], Type::Any, 1);
        reg("json_stringify", vec![Type::Any], Type::String, 1);
        reg("json_pretty", vec![Type::Any], Type::String, 1);

        // ================================================================
        // TCP Networking built-in functions
        // ================================================================
        reg("tcp_connect", vec![Type::String, Type::Int], Type::Int, 2);
        reg("tcp_write", vec![Type::Int, Type::String], Type::Int, 2);
        reg("tcp_read", vec![Type::Int, Type::Int], Type::String, 2);
        reg("tcp_close", vec![Type::Int], Type::Bool, 1);
        reg("dns_lookup", vec![Type::String], Type::String, 1);

        // ================================================================
        // OS built-in functions
        // ================================================================
        reg("getcwd", vec![], Type::String, 0);
        reg("chdir", vec![Type::String], Type::Bool, 1);
        reg("mkdir", vec![Type::String], Type::Bool, 1);
        reg("mkdir_all", vec![Type::String], Type::Bool, 1);
        reg("rmdir", vec![Type::String], Type::Bool, 1);
        reg("remove", vec![Type::String], Type::Bool, 1);
        reg("remove_all", vec![Type::String], Type::Bool, 1);
        reg(
            "listdir",
            vec![Type::String],
            Type::Array(Box::new(Type::String)),
            1,
        );
        reg("is_dir", vec![Type::String], Type::Bool, 1);
        reg("is_file", vec![Type::String], Type::Bool, 1);
        reg("rename", vec![Type::String, Type::String], Type::Bool, 2);
        reg("copy", vec![Type::String, Type::String], Type::Bool, 2);

        // ================================================================
        // Regex built-in functions
        // ================================================================
        reg(
            "regex_match",
            vec![Type::String, Type::String],
            Type::Bool,
            2,
        );
        reg(
            "regex_find",
            vec![Type::String, Type::String],
            Type::String,
            2,
        );
        reg(
            "regex_find_all",
            vec![Type::String, Type::String],
            Type::Array(Box::new(Type::String)),
            2,
        );
        reg(
            "regex_replace",
            vec![Type::String, Type::String, Type::String],
            Type::String,
            3,
        );
        reg(
            "regex_replace_all",
            vec![Type::String, Type::String, Type::String],
            Type::String,
            3,
        );
        reg(
            "regex_split",
            vec![Type::String, Type::String],
            Type::Array(Box::new(Type::String)),
            2,
        );
        reg(
            "regex_captures",
            vec![Type::String, Type::String],
            Type::Array(Box::new(Type::String)),
            2,
        );
        reg("regex_is_valid", vec![Type::String], Type::Bool, 1);

        // ================================================================
        // UUID built-in functions
        // ================================================================
        reg("uuid_v4", vec![], Type::String, 0);
        reg("uuid_v7", vec![], Type::String, 0);
        reg("uuid_is_valid", vec![Type::String], Type::Bool, 1);
        reg("uuid_nil", vec![], Type::String, 0);

        // ================================================================
        // Math built-in functions
        // ================================================================
        reg("sqrt", vec![Type::Float], Type::Float, 1);
        reg("pow", vec![Type::Float, Type::Float], Type::Float, 2);
        reg("exp", vec![Type::Float], Type::Float, 1);
        reg("ln", vec![Type::Float], Type::Float, 1);
        reg("log10", vec![Type::Float], Type::Float, 1);
        reg("log2", vec![Type::Float], Type::Float, 1);
        reg("sin", vec![Type::Float], Type::Float, 1);
        reg("cos", vec![Type::Float], Type::Float, 1);
        reg("tan", vec![Type::Float], Type::Float, 1);
        reg("asin", vec![Type::Float], Type::Float, 1);
        reg("acos", vec![Type::Float], Type::Float, 1);
        reg("atan", vec![Type::Float], Type::Float, 1);
        reg("atan2", vec![Type::Float, Type::Float], Type::Float, 2);
        reg("sinh", vec![Type::Float], Type::Float, 1);
        reg("cosh", vec![Type::Float], Type::Float, 1);
        reg("tanh", vec![Type::Float], Type::Float, 1);
        reg("floor", vec![Type::Float], Type::Float, 1);
        reg("ceil", vec![Type::Float], Type::Float, 1);
        reg("round", vec![Type::Float], Type::Float, 1);
        reg("trunc", vec![Type::Float], Type::Float, 1);
        reg("abs", vec![Type::Float], Type::Float, 1);
        reg("is_nan", vec![Type::Float], Type::Bool, 1);
        reg("is_infinite", vec![Type::Float], Type::Bool, 1);
        reg("is_finite", vec![Type::Float], Type::Bool, 1);

        // These core signatures are part of the named-argument contract in
        // the formal specification. Keep names/default metadata alongside the
        // builtin function types so calls take the same validation path as
        // user-defined functions instead of silently treating unknown names
        // as positional arguments.
        for (name, parameter) in [
            ("print", "value"),
            ("println", "value"),
            ("assert", "condition"),
        ] {
            env.register_fn_param_names(name, vec![parameter.to_string()]);
            env.register_fn_param_defaults(name, vec![false]);
        }

        env
    }

    pub fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    pub fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    /// Define a binding in the innermost scope, assigning it a fresh stable
    /// [`SymbolId`]. The assigned id is returned so callers can record a
    /// declaration entry in the semantic tables.
    pub fn define(&mut self, mut symbol: Symbol) -> SymbolId {
        let id = SymbolId(self.next_symbol_id);
        self.next_symbol_id += 1;
        symbol.id = id;
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(symbol.name.clone(), symbol);
        }
        id
    }

    pub fn lookup(&self, name: &str) -> Option<&Symbol> {
        for scope in self.scopes.iter().rev() {
            if let Some(symbol) = scope.get(name) {
                return Some(symbol);
            }
        }
        None
    }

    /// Iterate all symbol names currently visible across active scopes
    /// (locals, parameters, constants, functions, extern functions, builtins).
    pub(super) fn visible_symbol_names(&self) -> impl Iterator<Item = &str> {
        self.scopes
            .iter()
            .flat_map(|scope| scope.keys().map(String::as_str))
    }

    /// Iterate all declared type names (structs, classes, enums, interfaces,
    /// aliases, and built-in primitive/Result entries).
    pub(super) fn type_names(&self) -> impl Iterator<Item = &str> {
        self.type_defs.keys().map(String::as_str)
    }

    /// Iterate declared struct and class names (valid targets for aggregate
    /// literals and static method receivers).
    pub(super) fn aggregate_type_names(&self) -> impl Iterator<Item = &str> {
        self.type_defs.iter().filter_map(|(name, def)| {
            matches!(
                def.kind,
                TypeDefKind::Struct { .. } | TypeDefKind::Class { .. }
            )
            .then_some(name.as_str())
        })
    }

    /// Iterate declared class names.
    pub(super) fn class_names(&self) -> impl Iterator<Item = &str> {
        self.type_defs.iter().filter_map(|(name, def)| {
            matches!(def.kind, TypeDefKind::Class { .. }).then_some(name.as_str())
        })
    }

    /// Iterate declared enum names.
    pub(super) fn enum_names(&self) -> impl Iterator<Item = &str> {
        self.type_defs.iter().filter_map(|(name, def)| {
            matches!(def.kind, TypeDefKind::Enum { .. }).then_some(name.as_str())
        })
    }

    /// Iterate declared trait names.
    pub(super) fn trait_names(&self) -> impl Iterator<Item = &str> {
        self.trait_defs.keys().map(String::as_str)
    }

    /// Refine an array binding after `push` supplies a value.
    ///
    /// Empty arrays learn their first element type. Concrete homogeneous arrays
    /// never widen implicitly: doing so would make an alias retain the old
    /// element type while the shared storage changes representation. Explicit
    /// `[any]` is the opt-in heterogeneous representation.
    pub(super) fn refine_array_for_push(&mut self, id: SymbolId, element: Type) -> Option<Type> {
        for scope in self.scopes.iter_mut().rev() {
            let Some(symbol) = scope.values_mut().find(|symbol| symbol.id == id) else {
                continue;
            };
            let Type::Array(inner) = &symbol.ty else {
                return None;
            };
            let next = if matches!(inner.as_ref(), Type::Unknown | Type::TypeVar(_)) {
                element
            } else if element.is_compatible_with(inner) && inner.is_compatible_with(&element) {
                return Some(symbol.ty.clone());
            } else {
                return None;
            };
            symbol.ty = Type::Array(Box::new(next));
            return Some(symbol.ty.clone());
        }
        None
    }

    /// Refine a directly-bound channel returned by `chan()` once its first
    /// send supplies the payload type. Stable symbol identity makes this safe
    /// across nested scopes and shadowing.
    pub(super) fn refine_unknown_channel(&mut self, id: SymbolId, element: Type) -> bool {
        for scope in self.scopes.iter_mut().rev() {
            let Some(symbol) = scope.values_mut().find(|symbol| symbol.id == id) else {
                continue;
            };
            let Type::Channel(inner) = &symbol.ty else {
                return false;
            };
            if !matches!(inner.as_ref(), Type::Unknown | Type::TypeVar(_)) {
                return false;
            }
            symbol.ty = Type::Channel(Box::new(element));
            return true;
        }
        false
    }

    pub fn lookup_type(&self, name: &str) -> Option<&TypeDef> {
        self.type_defs.get(name)
    }

    pub fn define_type(&mut self, def: TypeDef) {
        self.type_defs.insert(def.name.clone(), def);
    }

    pub fn fresh_type_var(&mut self) -> Type {
        let id = self.next_type_var;
        self.next_type_var += 1;
        Type::TypeVar(id)
    }

    /// Record a type error. Errors that do not yet have a dedicated
    /// [`CheckerError`] variant are stored as `GenericError`, so every error
    /// flows through the structured channel with its span intact.
    pub fn error(&mut self, span: &Span, message: String) {
        self.structured_errors.push(CheckerError::GenericError {
            message,
            span: span.clone(),
        });
    }

    /// Add a method from an impl block
    pub fn add_impl_method(&mut self, type_name: &str, method: ImplMethod) {
        let type_name = self.canonical_impl_owner(type_name);
        self.impl_methods.entry(type_name).or_default().push(method);
    }

    /// Get methods for a type from impl blocks
    pub fn get_impl_methods(&self, type_name: &str) -> Option<&Vec<ImplMethod>> {
        let canonical = self.canonical_impl_owner(type_name);
        self.impl_methods
            .get(type_name)
            .or_else(|| self.impl_methods.get(&canonical))
    }

    /// Look up a specific method for a type
    pub fn lookup_method(&self, type_name: &str, method_name: &str) -> Option<&ImplMethod> {
        let canonical = self.canonical_impl_owner(type_name);
        self.impl_methods
            .get(type_name)
            .or_else(|| self.impl_methods.get(&canonical))
            .and_then(|methods| methods.iter().find(|m| m.name == method_name))
    }

    /// Resolve the owner spelling used by an impl to the one runtime and
    /// checker dispatch use. Type aliases are transparent, including aliases
    /// of aliases and aliases of array element types.
    pub(super) fn canonical_impl_owner(&self, type_name: &str) -> String {
        fn canonical_type(env: &TypeEnv, ty: &Type, seen: &mut HashSet<String>) -> Type {
            match ty {
                Type::Array(inner) => Type::Array(Box::new(canonical_type(env, inner, seen))),
                Type::Struct(name)
                | Type::Class(name)
                | Type::Enum(name)
                | Type::Interface(name) => {
                    if seen.insert(name.clone()) {
                        if let Some(TypeDef {
                            kind: TypeDefKind::Alias(target),
                            ..
                        }) = env.lookup_type(name)
                        {
                            return canonical_type(env, target, seen);
                        }
                    }
                    ty.clone()
                }
                other => other.clone(),
            }
        }

        let ty =
            if let (Some(inner), true) = (type_name.strip_prefix('['), type_name.ends_with(']')) {
                Type::Array(Box::new(canonical_type(
                    self,
                    &self.owner_type_from_name(&inner[..inner.len() - 1]),
                    &mut HashSet::new(),
                )))
            } else {
                self.owner_type_from_name(type_name)
            };
        canonical_type(self, &ty, &mut HashSet::new()).display_name()
    }

    pub(super) fn owner_type_from_name(&self, type_name: &str) -> Type {
        match type_name {
            "int" => Type::Int,
            "float" => Type::Float,
            "bool" => Type::Bool,
            "string" => Type::String,
            "char" => Type::Char,
            "void" => Type::Void,
            "int8" => Type::Int8,
            "int16" => Type::Int16,
            "int32" => Type::Int32,
            "int64" => Type::Int64,
            "uint8" | "byte" => Type::UInt8,
            "uint16" => Type::UInt16,
            "uint32" => Type::UInt32,
            "uint64" => Type::UInt64,
            _ => match self
                .lookup_type(type_name)
                .map(|definition| &definition.kind)
            {
                Some(TypeDefKind::Alias(ty)) => ty.clone(),
                Some(TypeDefKind::Class { .. }) => Type::Class(type_name.to_string()),
                Some(TypeDefKind::Struct { .. }) => Type::Struct(type_name.to_string()),
                Some(TypeDefKind::Enum { .. }) => Type::Enum(type_name.to_string()),
                Some(TypeDefKind::Interface { .. }) => Type::Interface(type_name.to_string()),
                None => Type::Struct(type_name.to_string()),
            },
        }
    }

    /// Add a trait definition
    pub fn add_trait(&mut self, trait_name: &str, methods: Vec<ImplMethod>) {
        self.trait_defs.insert(trait_name.to_string(), methods);
    }

    /// Get trait definition by name
    pub fn get_trait(&self, trait_name: &str) -> Option<&Vec<ImplMethod>> {
        self.trait_defs.get(trait_name)
    }

    /// Add a trait implementation
    pub fn add_trait_impl(&mut self, trait_name: &str, type_name: &str, methods: Vec<ImplMethod>) {
        let type_name = self.canonical_impl_owner(type_name);
        self.trait_impls
            .insert((trait_name.to_string(), type_name), methods);
    }

    /// Get all fields for a class, including inherited fields from parent classes
    pub fn get_class_fields(&self, class_name: &str) -> Vec<(String, Type, bool)> {
        let mut all_fields = Vec::new();
        let mut current_class = Some(class_name.to_string());
        let mut visited = HashSet::new();

        while let Some(class) = current_class {
            if !visited.insert(class.clone()) {
                break;
            }
            if let Some(type_def) = self.lookup_type(&class) {
                if let TypeDefKind::Class { parent, fields, .. } = &type_def.kind {
                    // Add parent fields first (so child fields can override)
                    current_class = parent.clone();
                    // Prepend to maintain proper order (parent fields first)
                    for field in fields.iter().rev() {
                        all_fields.insert(0, field.clone());
                    }
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        all_fields
    }

    /// Get all methods for a class, including inherited methods from parent classes
    pub fn get_class_methods(&self, class_name: &str) -> Vec<(String, Type, bool)> {
        let mut all_methods = Vec::new();
        let mut current_class = Some(class_name.to_string());
        let mut visited = HashSet::new();

        while let Some(class) = current_class {
            if !visited.insert(class.clone()) {
                break;
            }
            if let Some(type_def) = self.lookup_type(&class) {
                if let TypeDefKind::Class {
                    parent, methods, ..
                } = &type_def.kind
                {
                    current_class = parent.clone();
                    // Add methods, later ones (from child) will be found first in lookups
                    all_methods.extend(methods.iter().cloned());
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        all_methods
    }

    /// Check if a class has a parent class
    pub fn get_parent_class(&self, class_name: &str) -> Option<String> {
        self.lookup_type(class_name).and_then(|type_def| {
            if let TypeDefKind::Class { parent, .. } = &type_def.kind {
                parent.clone()
            } else {
                None
            }
        })
    }

    /// Return whether an inline method has an explicit `self` receiver.
    ///
    /// Class methods may be inherited, so walk the single-parent chain while
    /// guarding against malformed cyclic declarations during error recovery.
    pub fn declared_method_has_self(&self, type_name: &str, method_name: &str) -> Option<bool> {
        let mut current = type_name.to_string();
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(current.clone()) {
                return None;
            }
            if let Some(has_self) = self
                .declared_method_receivers
                .get(&(current.clone(), method_name.to_string()))
            {
                return Some(*has_self);
            }
            let type_def = self.lookup_type(&current)?;
            match &type_def.kind {
                TypeDefKind::Class { parent, .. } => {
                    let Some(parent) = parent else {
                        return None;
                    };
                    current = parent.clone();
                }
                // Struct methods are never inherited, but their receiver
                // metadata is still needed to distinguish instance methods
                // from static methods during structural interface checks.
                TypeDefKind::Struct { .. } => return None,
                _ => return None,
            }
        }
    }

    /// Check nominal class subtyping through the declared parent graph.
    ///
    /// This relation intentionally only applies to classes. Structs remain
    /// nominally distinct even when their fields happen to match.
    pub fn is_class_subtype(&self, child: &str, parent: &str) -> bool {
        if child == parent {
            return true;
        }
        let mut current = child.to_string();
        let mut visited = HashSet::new();
        while visited.insert(current.clone()) {
            let Some(next) = self.get_parent_class(&current) else {
                return false;
            };
            if next == parent {
                return true;
            }
            current = next;
        }
        false
    }

    pub(super) fn register_declared_method_receiver(
        &mut self,
        type_name: &str,
        method_name: &str,
        has_self: bool,
    ) {
        self.declared_method_receivers
            .insert((type_name.to_string(), method_name.to_string()), has_self);
    }

    pub(super) fn register_declared_method_defaults(
        &mut self,
        type_name: &str,
        method_name: &str,
        has_defaults: Vec<bool>,
    ) {
        self.declared_method_defaults.insert(
            (type_name.to_string(), method_name.to_string()),
            has_defaults,
        );
    }

    pub(super) fn register_declared_method_param_names(
        &mut self,
        type_name: &str,
        method_name: &str,
        param_names: Vec<String>,
    ) {
        self.declared_method_param_names.insert(
            (type_name.to_string(), method_name.to_string()),
            param_names,
        );
    }

    /// Return parameter names for an inline method, walking inherited classes
    /// while guarding malformed cycles.
    pub(super) fn declared_method_param_names(
        &self,
        type_name: &str,
        method_name: &str,
    ) -> Option<Vec<String>> {
        let mut current = type_name.to_string();
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(current.clone()) {
                return None;
            }
            if let Some(names) = self
                .declared_method_param_names
                .get(&(current.clone(), method_name.to_string()))
            {
                return Some(names.clone());
            }
            let type_def = self.lookup_type(&current)?;
            let TypeDefKind::Class { parent, .. } = &type_def.kind else {
                return None;
            };
            let Some(parent) = parent else {
                return None;
            };
            current = parent.clone();
        }
    }

    /// Return the default mask for the declaration that supplies a method,
    /// walking inherited classes while guarding malformed cycles.
    pub(super) fn declared_method_defaults(
        &self,
        type_name: &str,
        method_name: &str,
    ) -> Option<Vec<bool>> {
        let mut current = type_name.to_string();
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(current.clone()) {
                return None;
            }
            if let Some(defaults) = self
                .declared_method_defaults
                .get(&(current.clone(), method_name.to_string()))
            {
                return Some(defaults.clone());
            }
            let type_def = self.lookup_type(&current)?;
            let TypeDefKind::Class { parent, .. } = &type_def.kind else {
                return None;
            };
            let Some(parent) = parent else {
                return None;
            };
            current = parent.clone();
        }
    }

    /// Register a generic function with its type parameter names
    pub fn register_generic_function(&mut self, name: &str, type_params: Vec<String>) {
        if !type_params.is_empty() {
            self.generic_functions.insert(name.to_string(), type_params);
        }
    }

    /// Get the type parameter names for a generic function
    pub fn get_generic_function(&self, name: &str) -> Option<&Vec<String>> {
        self.generic_functions.get(name)
    }

    /// Check if a function is generic
    pub fn is_generic_function(&self, name: &str) -> bool {
        self.generic_functions.contains_key(name)
    }

    pub(super) fn register_generic_type(&mut self, name: &str, type_params: Vec<String>) {
        if !type_params.is_empty() {
            self.generic_type_params
                .insert(name.to_string(), type_params);
        }
    }

    pub(super) fn generic_type_params(&self, name: &str) -> Option<&[String]> {
        self.generic_type_params.get(name).map(Vec::as_slice)
    }

    pub(super) fn register_generic_method(
        &mut self,
        owner: &str,
        method: &str,
        type_params: Vec<String>,
    ) {
        if !type_params.is_empty() {
            self.generic_method_params
                .insert((owner.to_string(), method.to_string()), type_params);
        }
    }

    pub(super) fn generic_method_params(&self, owner: &str, method: &str) -> Option<&[String]> {
        self.generic_method_params
            .get(&(owner.to_string(), method.to_string()))
            .map(Vec::as_slice)
    }

    /// Record the declared parameter names of a function (in order), so named
    /// arguments at call sites can be matched/reordered by name.
    pub fn register_fn_param_names(&mut self, name: &str, param_names: Vec<String>) {
        self.fn_param_names.insert(name.to_string(), param_names);
    }

    /// Look up the declared parameter names for a function by name.
    pub fn fn_param_names(&self, name: &str) -> Option<&Vec<String>> {
        self.fn_param_names.get(name)
    }

    /// Record, per parameter (in declaration order), whether it has a default
    /// value. Parallel to [`register_fn_param_names`].
    pub fn register_fn_param_defaults(&mut self, name: &str, has_defaults: Vec<bool>) {
        self.fn_param_defaults
            .insert(name.to_string(), has_defaults);
    }

    /// Look up the per-parameter has-default flags for a function by name.
    pub fn fn_param_defaults(&self, name: &str) -> Option<&Vec<bool>> {
        self.fn_param_defaults.get(name)
    }

    pub fn has_errors(&self) -> bool {
        !self.structured_errors.is_empty()
    }

    pub fn get_structured_errors(&self) -> &[CheckerError] {
        &self.structured_errors
    }

    /// Build a name-keyed snapshot of every user/built-in type's members
    /// (fields + methods) drawn from `type_defs` and `impl_methods`. This is a
    /// read-only copy so consumers (e.g. the LSP) can enumerate members after the
    /// checker has been dropped, without depending on `TypeEnv` internals.
    pub fn collect_type_members(&self) -> HashMap<String, crate::sema::TypeMembers> {
        use crate::sema::{MemberInfo, TypeMembers};

        let mut out: HashMap<String, TypeMembers> = HashMap::new();

        let push_field = |entry: &mut TypeMembers, name: &str, ty: &Type| {
            entry.fields.push(MemberInfo {
                name: name.to_string(),
                ty: ty.clone(),
            });
        };
        let push_method = |entry: &mut TypeMembers, name: &str, ty: &Type| {
            entry.methods.push(MemberInfo {
                name: name.to_string(),
                ty: ty.clone(),
            });
        };

        // Fields and inline methods from struct/class declarations.
        for (name, def) in &self.type_defs {
            let entry = out.entry(name.clone()).or_default();
            match &def.kind {
                TypeDefKind::Struct { fields, methods } => {
                    for (fname, fty, _) in fields {
                        push_field(entry, fname, fty);
                    }
                    for (mname, mty, _) in methods {
                        push_method(entry, mname, mty);
                    }
                }
                TypeDefKind::Class {
                    fields, methods, ..
                } => {
                    for (fname, fty, _) in fields {
                        push_field(entry, fname, fty);
                    }
                    for (mname, mty, _) in methods {
                        push_method(entry, mname, mty);
                    }
                }
                TypeDefKind::Interface { methods } => {
                    for (mname, mty) in methods {
                        push_method(entry, mname, mty);
                    }
                }
                _ => {}
            }
        }

        // impl-block methods (including methods on built-in types like `string`).
        for (type_name, methods) in &self.impl_methods {
            let entry = out.entry(type_name.clone()).or_default();
            for method in methods {
                // Drop the implicit `self` receiver so signatures read naturally.
                let params: Vec<Type> = method
                    .params
                    .iter()
                    .filter(|(name, _)| name != "self")
                    .map(|(_, t)| t.clone())
                    .collect();
                let required_params = method
                    .required_params
                    .saturating_sub(usize::from(method.has_self));
                let fn_ty = Type::Function {
                    params,
                    return_type: Box::new(method.return_type.clone()),
                    required_params,
                };
                push_method(entry, &method.name, &fn_ty);
            }
        }

        // A subclass's public semantic view includes inherited members, with
        // the nearest declaration winning. This keeps LSP/member consumers in
        // sync with the checker relation used for calls and interfaces.
        for (name, def) in &self.type_defs {
            if !matches!(def.kind, TypeDefKind::Class { .. }) {
                continue;
            }
            let entry = out.entry(name.clone()).or_default();
            entry.fields.clear();
            entry.methods.clear();
            for (field_name, field_ty, _) in self.get_class_fields(name) {
                push_field(entry, &field_name, &field_ty);
            }
            for (method_name, method_ty, _) in self.get_class_methods(name) {
                push_method(entry, &method_name, &method_ty);
            }
        }

        out
    }

    /// Record a structured error (preferred over string-based error())
    pub fn record_error(&mut self, error: CheckerError) {
        self.structured_errors.push(error);
    }
}

impl Default for TypeEnv {
    fn default() -> Self {
        Self::new()
    }
}

//! Core type representations and predicates for the Lira type checker.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Compiler-private nominal type used for built-in range values.
///
/// The spelling is not producible by Lira source, so a user-defined `struct
/// Range` remains an ordinary, non-iterable struct.
pub const BUILTIN_RANGE_TYPE: &str = "$lira_builtin_range";

/// Internal type representation
#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    // Primitive types
    Int,   // Default integer (64-bit signed)
    Float, // Default float (64-bit)
    Bool,
    String,
    Char,
    Void,
    Null,

    // Sized integer types
    Int8,
    Int16,
    Int32,
    Int64,
    UInt8,
    UInt16,
    UInt32,
    UInt64,

    // Compound types
    Array(Box<Type>),
    /// A channel carrying values of the element type.
    Channel(Box<Type>),
    Tuple(Vec<Type>),
    Map(Box<Type>, Box<Type>),
    Optional(Box<Type>),
    Result {
        ok_type: Box<Type>,
        err_type: Box<Type>,
    },

    // Function type
    Function {
        params: Vec<Type>,
        return_type: Box<Type>,
        /// Number of required parameters (those without defaults)
        required_params: usize,
    },

    // User-defined types
    Class(String),
    Struct(String),
    Enum(String),
    Interface(String),

    // Type variable for inference
    TypeVar(u32),

    // Unknown type (error recovery)
    Unknown,

    // Any type (for compatibility)
    Any,

    // Generic type parameter (e.g., T in fn identity<T>)
    //
    // Runtime model: TYPE ERASURE. This is the intended, supported strategy —
    // not a placeholder for monomorphization. A `TypeParam` is checked at the
    // type level (including its trait bounds, e.g. `T: Numeric`) and then erased
    // to a uniform runtime representation (`Any`) during codegen. There is a
    // single bytecode version of each generic function, shared by all concrete
    // type arguments. See docs/lira/ROADMAP.md for the generics design.
    TypeParam(String),
}

impl Type {
    /// Whether this is the compiler-created range type rather than a
    /// source-defined aggregate with a similar name or fields.
    pub fn is_builtin_range(&self) -> bool {
        matches!(self, Type::Struct(name) if name == BUILTIN_RANGE_TYPE)
    }

    pub(super) fn contains_unresolved_storage_type(&self) -> bool {
        match self {
            Type::Unknown | Type::TypeVar(_) => true,
            Type::Array(inner) | Type::Channel(inner) | Type::Optional(inner) => {
                inner.contains_unresolved_storage_type()
            }
            Type::Tuple(elements) => elements.iter().any(Type::contains_unresolved_storage_type),
            Type::Map(key, value) => {
                key.contains_unresolved_storage_type() || value.contains_unresolved_storage_type()
            }
            Type::Result { ok_type, err_type } => {
                ok_type.contains_unresolved_storage_type()
                    || err_type.contains_unresolved_storage_type()
            }
            Type::Function {
                params,
                return_type,
                ..
            } => {
                params.iter().any(Type::contains_unresolved_storage_type)
                    || return_type.contains_unresolved_storage_type()
            }
            _ => false,
        }
    }

    pub(super) fn contains_unresolved_mutable_storage(&self) -> bool {
        match self {
            Type::Array(inner) | Type::Channel(inner) => inner.contains_unresolved_storage_type(),
            Type::Map(key, value) => {
                key.contains_unresolved_storage_type() || value.contains_unresolved_storage_type()
            }
            Type::Tuple(elements) => elements
                .iter()
                .any(Type::contains_unresolved_mutable_storage),
            Type::Optional(inner) => inner.contains_unresolved_mutable_storage(),
            Type::Result { ok_type, err_type } => {
                ok_type.contains_unresolved_mutable_storage()
                    || err_type.contains_unresolved_mutable_storage()
            }
            _ => false,
        }
    }

    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            Type::Int
                | Type::Float
                | Type::Int8
                | Type::Int16
                | Type::Int32
                | Type::Int64
                | Type::UInt8
                | Type::UInt16
                | Type::UInt32
                | Type::UInt64
        )
    }

    pub fn is_integer(&self) -> bool {
        matches!(
            self,
            Type::Int
                | Type::Int8
                | Type::Int16
                | Type::Int32
                | Type::Int64
                | Type::UInt8
                | Type::UInt16
                | Type::UInt32
                | Type::UInt64
        )
    }

    pub fn is_signed_integer(&self) -> bool {
        matches!(
            self,
            Type::Int | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64
        )
    }

    pub fn is_unsigned_integer(&self) -> bool {
        matches!(
            self,
            Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64
        )
    }

    /// Check if this is an unconstrained generic type parameter
    pub fn is_type_param(&self) -> bool {
        matches!(self, Type::TypeParam(_))
    }

    pub fn is_compatible_with(&self, other: &Type) -> bool {
        match (self, other) {
            (Type::Any, _) | (_, Type::Any) => true,
            (Type::Unknown, _) | (_, Type::Unknown) => true,
            // TypeParam is only compatible with the same TypeParam
            (Type::TypeParam(a), Type::TypeParam(b)) => a == b,
            // Mutable containers are invariant. An unknown element still
            // participates in inference only while its fresh literal/builtin
            // result has not crossed an aliasing boundary.
            (Type::Array(a), Type::Array(b)) | (Type::Channel(a), Type::Channel(b)) => {
                a == b && !a.contains_unresolved_storage_type()
            }
            // Tuples are immutable value aggregates and are covariant by
            // position.
            (Type::Tuple(a), Type::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.is_compatible_with(b))
            }
            // Maps are mutable and invariant in both key and value types.
            (Type::Map(a_key, a_value), Type::Map(b_key, b_value)) => {
                a_key == b_key
                    && a_value == b_value
                    && !a_key.contains_unresolved_storage_type()
                    && !a_value.contains_unresolved_storage_type()
            }
            (Type::Null, Type::Optional(_)) => true,
            (Type::Optional(a), Type::Optional(b)) => a.is_compatible_with(b),
            (a, Type::Optional(b)) => a.is_compatible_with(b),
            // Result type compatibility
            (
                Type::Result {
                    ok_type: a_ok,
                    err_type: a_err,
                },
                Type::Result {
                    ok_type: b_ok,
                    err_type: b_err,
                },
            ) => a_ok.is_compatible_with(b_ok) && a_err.is_compatible_with(b_err),
            // Float coercion
            (Type::Int, Type::Float) | (Type::Float, Type::Int) => true,
            // Integer type coercion (widening is allowed)
            (a, b) if a.is_integer() && b.is_integer() => true,
            // Integer to float coercion
            (a, Type::Float) if a.is_integer() => true,
            (Type::Float, b) if b.is_integer() => true,
            // Function type compatibility (ignores required_params, compares signatures)
            (
                Type::Function {
                    params: a_params,
                    return_type: a_ret,
                    ..
                },
                Type::Function {
                    params: b_params,
                    return_type: b_ret,
                    ..
                },
            ) => {
                a_params.len() == b_params.len()
                    && a_params
                        .iter()
                        .zip(b_params.iter())
                        .all(|(a, b)| b.is_compatible_with(a))
                    && a_ret.is_compatible_with(b_ret)
            }
            (a, b) => a == b,
        }
    }

    /// Get the bit width of an integer type
    pub fn integer_bits(&self) -> Option<u8> {
        match self {
            Type::Int8 | Type::UInt8 => Some(8),
            Type::Int16 | Type::UInt16 => Some(16),
            Type::Int32 | Type::UInt32 => Some(32),
            Type::Int | Type::Int64 | Type::UInt64 => Some(64),
            _ => None,
        }
    }

    /// Get a user-friendly display name for this type
    pub fn display_name(&self) -> String {
        match self {
            Type::Int => "int".to_string(),
            Type::Float => "float".to_string(),
            Type::Bool => "bool".to_string(),
            Type::String => "string".to_string(),
            Type::Char => "char".to_string(),
            Type::Void => "void".to_string(),
            Type::Null => "null".to_string(),
            Type::Int8 => "int8".to_string(),
            Type::Int16 => "int16".to_string(),
            Type::Int32 => "int32".to_string(),
            Type::Int64 => "int64".to_string(),
            Type::UInt8 => "uint8".to_string(),
            Type::UInt16 => "uint16".to_string(),
            Type::UInt32 => "uint32".to_string(),
            Type::UInt64 => "uint64".to_string(),
            Type::Array(elem) => format!("[{}]", elem.display_name()),
            Type::Channel(elem) => format!("Channel<{}>", elem.display_name()),
            Type::Tuple(types) => {
                let inner: Vec<_> = types.iter().map(|t| t.display_name()).collect();
                format!("({})", inner.join(", "))
            }
            Type::Map(k, v) => format!("Map<{}, {}>", k.display_name(), v.display_name()),
            Type::Optional(inner) => format!("{}?", inner.display_name()),
            Type::Result { ok_type, err_type } => {
                format!(
                    "Result<{}, {}>",
                    ok_type.display_name(),
                    err_type.display_name()
                )
            }
            Type::Function {
                params,
                return_type,
                ..
            } => {
                let param_str: Vec<_> = params.iter().map(|t| t.display_name()).collect();
                format!(
                    "fn({}) -> {}",
                    param_str.join(", "),
                    return_type.display_name()
                )
            }
            Type::Class(name) => name.clone(),
            Type::Struct(name) if name == BUILTIN_RANGE_TYPE => "range".to_string(),
            Type::Struct(name) => name.clone(),
            Type::Enum(name) => name.clone(),
            Type::Interface(name) => name.clone(),
            Type::TypeVar(id) => format!("?{}", id),
            Type::Any => "any".to_string(),
            Type::Unknown => "unknown".to_string(),
            Type::TypeParam(name) => name.clone(),
        }
    }
}

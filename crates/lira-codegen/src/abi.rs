//! Mapping Lira's checked types onto Cranelift's machine types.
//!
//! Lira is statically typed, so nothing here is a guess: an `int` is an `i64`
//! register, a `float` is an `f64` register, a `bool` is an `i8`, and every
//! heap value is a plain pointer. There are no tag bits, no NaN boxing, and no
//! unboxing guards in the emitted code.

use cranelift_codegen::ir::{types, Type as ClifType};
pub use lira_native_runtime::{LiraHeader, LiraStr};
use lirac::checker::Type;

use crate::error::{CodegenError, CodegenResult};

/// How a Lira value is held in a register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repr {
    /// 64-bit signed/unsigned integer. Narrower integer types widen into this.
    Int,
    /// IEEE-754 double.
    Float,
    /// 0 or 1 in an i8.
    Bool,
    /// A pointer to a heap object with a `LiraHeader`.
    Ref,
    /// No value at all.
    Void,
}

impl Repr {
    /// The Cranelift type for this representation. `Void` has none.
    pub fn clif(self, pointer_ty: ClifType) -> Option<ClifType> {
        match self {
            Repr::Int => Some(types::I64),
            Repr::Float => Some(types::F64),
            Repr::Bool => Some(types::I8),
            Repr::Ref => Some(pointer_ty),
            Repr::Void => None,
        }
    }

    pub fn is_ref(self) -> bool {
        matches!(self, Repr::Ref)
    }
}

/// Classify a checked type into its register representation.
pub fn repr_of(ty: &Type) -> CodegenResult<Repr> {
    Ok(match ty {
        Type::Int
        | Type::Int8
        | Type::Int16
        | Type::Int32
        | Type::Int64
        | Type::UInt8
        | Type::UInt16
        | Type::UInt32
        // A `char` is an integer code point at run time, matching the bytecode
        // VM, which has no separate character value and prints `'a'` as `97`.
        | Type::Char
        | Type::UInt64 => Repr::Int,
        Type::Float => Repr::Float,
        Type::Bool => Repr::Bool,
        Type::Void => Repr::Void,
        Type::String
        | Type::Array(_)
        | Type::Channel(_)
        | Type::Map(_, _)
        | Type::Struct(_)
        | Type::Class(_)
        | Type::Enum(_)
        | Type::Null => Repr::Ref,
        // Dynamic values are uniformly boxed.  The payload may be scalar or a
        // reference, but an `Any` register itself is always a pointer to the
        // runtime tag-and-payload object.
        Type::Any | Type::TypeParam(_) | Type::Interface(_) => Repr::Ref,
        // `T?` is always a nullable pointer. When `T` is already pointer-shaped
        // that is the pointer itself; a scalar has no bit pattern to spare for
        // null, so it is boxed (see `optional_is_boxed`).
        Type::Optional(_) => Repr::Ref,
        // A tuple is an array of uniform slots, as in the bytecode VM. The
        // element types differ per position, but `Type::Tuple` carries them, so
        // each slot is still read back at its declared type.
        Type::Tuple(_) => Repr::Ref,
        // `Result` is the built-in tagged union registered in `LayoutMap`.
        Type::Result { .. } => Repr::Ref,
        // A function value is a closure object: code pointer plus captures.
        Type::Function { .. } => Repr::Ref,
        // An unconstrained type variable is what an empty literal such as
        // `let xs = []` leaves behind: the bytecode VM can defer the decision to
        // run time, native code cannot.
        Type::TypeVar(_) | Type::Unknown => {
            return Err(CodegenError::unsupported(
                "this value's type is not pinned down; add an annotation such as `let xs: [int] = []`",
            ))
        }
    })
}

/// Whether `T?` stores its payload in a box rather than being the payload
/// pointer itself.
///
/// A `string?` is just a `string` that may be null. An `int?` cannot be: every
/// bit pattern of an `i64` is a valid `int`, so there is no spare value to mean
/// "none". Those wrap their payload in a one-slot heap cell, and null means
/// none.
pub fn optional_is_boxed(inner: &Type) -> bool {
    !repr_of(inner).map(|r| r.is_ref()).unwrap_or(false)
}

/// True when the type's values are unsigned, which decides between `sextend`
/// and `uextend` on a narrow load and between signed and unsigned comparisons.
pub fn is_unsigned(ty: &Type) -> bool {
    matches!(
        ty,
        Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64 | Type::Char
    )
}

/// Returns `true` when `name` is already a valid C identifier
/// (`[A-Za-z_][A-Za-z0-9_]*`).
fn is_c_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Map a Lira `extern fn` host symbol name to a deterministic C-linkable
/// symbol name suitable for ELF, Mach-O, and Cranelift JIT linking.
///
/// - Plain C identifiers (`[A-Za-z_][A-Za-z0-9_]*`, such as `host_add` or
///   `lira_host_gui_set_text`) are returned verbatim.
/// - Namespaced or non-identifier host names (such as `gui.set_text` or
///   `c_math.mul_add`) have every character outside `[A-Za-z0-9_]` replaced
///   with `_` and are prefixed with `lira_host_` (producing
///   `lira_host_gui_set_text`, `lira_host_c_math_mul_add`, etc.).
///
/// This mapping is idempotent: passing an already-mangled C name returns the
/// same name unchanged, so JIT host registration accepts either the dotted
/// Lira host name (`"gui.set_text"`) or its C symbol name
/// (`"lira_host_gui_set_text"`).
pub fn extern_c_symbol_name(host_name: &str) -> String {
    if is_c_identifier(host_name) {
        return host_name.to_owned();
    }
    let mut out = String::with_capacity("lira_host_".len() + host_name.len());
    out.push_str("lira_host_");
    for ch in host_name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}

/// Map a checked Lira type onto its C-ABI Cranelift type for `extern fn`
/// declarations.
///
/// Native `extern fn` declarations follow the exact C calling convention used
/// by `liblira_rt` (`lira_rt_*` functions) and this module's register
/// representations:
///
/// | Lira type | C / Rust `extern "C"` ABI |
/// | --- | --- |
/// | `int`, `int8`, `int16`, `int32`, `int64`, `uint8`/`byte`, `uint16`, `uint32`, `uint64`, `char` | `int64_t` / `i64` (narrower integers widen into 64-bit registers, matching [`Repr::Int`]) |
/// | `float` | `double` / `f64` |
/// | `bool` | `int8_t` / `i8` (`0` = false, non-zero = true; host returns are normalized to `0`/`1`) |
/// | `string` | `const LiraStr *` (parameter) / `LiraStr *` (return; allocate via [`alloc_lira_str`] or `lira_rt_str_new`) |
/// | `void` (or omitted return type) | `void` / `()` (return type only) |
///
/// Lira-managed composite and dynamic types (arrays, maps, channels, structs,
/// classes, enums, interfaces, optionals, tuples, `Result`, closures, `any`,
/// `null`, and unresolved/generic types) are rejected with
/// [`CodegenError::Unsupported`].
pub fn extern_abi_type(ty: &Type, pointer_ty: ClifType) -> CodegenResult<Option<ClifType>> {
    match ty {
        Type::Int
        | Type::Int8
        | Type::Int16
        | Type::Int32
        | Type::Int64
        | Type::UInt8
        | Type::UInt16
        | Type::UInt32
        | Type::UInt64
        | Type::Char => Ok(Some(types::I64)),
        Type::Float => Ok(Some(types::F64)),
        Type::Bool => Ok(Some(types::I8)),
        Type::String => Ok(Some(pointer_ty)),
        Type::Void => Ok(None),
        other => Err(CodegenError::unsupported(format!(
            "type `{}` is not supported at the native `extern fn` C-ABI boundary",
            other.display_name()
        ))),
    }
}

/// Borrow a UTF-8 string passed into a host `extern "C"` function as a Lira
/// `string` (`const LiraStr *`).
///
/// Returns `None` if `ptr` is null, misaligned, does not carry a string object
/// header, has an invalid length, or contains non-UTF-8 bytes.
///
/// # Safety
///
/// When non-null and aligned to [`LiraStr`], `ptr` must point to a live
/// [`LiraStr`] whose trailing flexible array contains at least `(*ptr).len`
/// initialized bytes for the duration of `'a`.
pub unsafe fn read_lira_str<'a>(ptr: *const LiraStr) -> Option<&'a str> {
    if ptr.is_null() || !(ptr as usize).is_multiple_of(std::mem::align_of::<LiraStr>()) {
        return None;
    }
    let string = &*ptr;
    const MAX_ABI_BYTES: i64 = isize::MAX as i64 - 24;
    if string.hdr.kind != crate::runtime::KIND_STRING as u32
        || !(0..=MAX_ABI_BYTES).contains(&string.len)
    {
        return None;
    }
    let bytes = std::slice::from_raw_parts(string.data.as_ptr(), string.len as usize);
    std::str::from_utf8(bytes).ok()
}

/// Allocate a GC-managed [`LiraStr`] owned by the native runtime.
///
/// Rust JIT host functions returning Lira `string` values can call this to
/// construct the returned `*mut LiraStr`.
///
/// # Safety
///
/// Must only be called while the native runtime is active (for example, inside
/// an `extern "C"` host function invoked by JIT-compiled Lira code).
pub unsafe fn alloc_lira_str(text: &str) -> *mut LiraStr {
    let len = i64::try_from(text.len()).expect("string length fits in i64");
    crate::runtime::lira_rt_str_new(text.as_ptr().cast::<std::ffi::c_char>(), len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_map_to_hardware_types() {
        assert_eq!(repr_of(&Type::Int).unwrap(), Repr::Int);
        assert_eq!(repr_of(&Type::Float).unwrap(), Repr::Float);
        assert_eq!(repr_of(&Type::Bool).unwrap(), Repr::Bool);
        assert_eq!(repr_of(&Type::Void).unwrap(), Repr::Void);
    }

    #[test]
    fn narrow_integers_widen_to_i64_registers() {
        for ty in [
            Type::Int8,
            Type::UInt16,
            Type::Int32,
            Type::UInt64,
            Type::Char,
        ] {
            assert_eq!(repr_of(&ty).unwrap(), Repr::Int);
            assert_eq!(repr_of(&ty).unwrap().clif(types::I64), Some(types::I64));
        }
    }

    #[test]
    fn heap_types_are_pointers() {
        assert!(repr_of(&Type::String).unwrap().is_ref());
        assert!(repr_of(&Type::Array(Box::new(Type::Int))).unwrap().is_ref());
        assert!(repr_of(&Type::Struct("P".into())).unwrap().is_ref());
        assert!(repr_of(&Type::Enum("E".into())).unwrap().is_ref());
    }

    #[test]
    fn function_values_are_pointers() {
        let ty = Type::Function {
            params: vec![Type::Int],
            return_type: Box::new(Type::Int),
            required_params: 1,
        };
        assert!(repr_of(&ty).unwrap().is_ref());
    }

    #[test]
    fn tuples_are_pointers() {
        assert!(repr_of(&Type::Tuple(vec![Type::Int, Type::String]))
            .unwrap()
            .is_ref());
    }

    #[test]
    fn optionals_are_pointers_and_scalars_among_them_are_boxed() {
        assert!(repr_of(&Type::Optional(Box::new(Type::Int)))
            .unwrap()
            .is_ref());
        assert!(repr_of(&Type::Optional(Box::new(Type::String)))
            .unwrap()
            .is_ref());
        // A reference is already nullable; a scalar needs a box around it.
        assert!(optional_is_boxed(&Type::Int));
        assert!(optional_is_boxed(&Type::Float));
        assert!(!optional_is_boxed(&Type::String));
        assert!(!optional_is_boxed(&Type::Array(Box::new(Type::Int))));
    }

    #[test]
    fn extern_c_symbol_name_preserves_c_idents_and_mangles_namespaced_names() {
        assert_eq!(extern_c_symbol_name("host_add"), "host_add");
        assert_eq!(extern_c_symbol_name("_private_fn2"), "_private_fn2");
        assert_eq!(
            extern_c_symbol_name("gui.set_text"),
            "lira_host_gui_set_text"
        );
        assert_eq!(
            extern_c_symbol_name("c_math.mul_add"),
            "lira_host_c_math_mul_add"
        );
        assert_eq!(
            extern_c_symbol_name("math.v2.scale-add"),
            "lira_host_math_v2_scale_add"
        );
        assert_eq!(
            extern_c_symbol_name("0leading_digit"),
            "lira_host_0leading_digit"
        );
        assert_eq!(extern_c_symbol_name(""), "lira_host_");
        // Idempotent: already-mangled C names map to themselves.
        assert_eq!(
            extern_c_symbol_name("lira_host_gui_set_text"),
            "lira_host_gui_set_text"
        );
        for sample in ["host_add", "gui.set_text", "a::b-c", "9x"] {
            let mangled = extern_c_symbol_name(sample);
            assert!(is_c_identifier(&mangled), "not a C ident: {mangled}");
            assert_eq!(extern_c_symbol_name(&mangled), mangled);
        }
    }

    #[test]
    fn extern_abi_type_accepts_c_abi_primitives_and_rejects_managed_types() {
        for int_ty in [
            Type::Int,
            Type::Int8,
            Type::Int16,
            Type::Int32,
            Type::Int64,
            Type::UInt8,
            Type::UInt16,
            Type::UInt32,
            Type::UInt64,
            Type::Char,
        ] {
            assert_eq!(
                extern_abi_type(&int_ty, types::I64).unwrap(),
                Some(types::I64)
            );
        }
        assert_eq!(
            extern_abi_type(&Type::Float, types::I64).unwrap(),
            Some(types::F64)
        );
        assert_eq!(
            extern_abi_type(&Type::Bool, types::I64).unwrap(),
            Some(types::I8)
        );
        assert_eq!(
            extern_abi_type(&Type::String, types::I64).unwrap(),
            Some(types::I64)
        );
        assert_eq!(extern_abi_type(&Type::Void, types::I64).unwrap(), None);

        for unsupported in [
            Type::Channel(Box::new(Type::Int)),
            Type::Array(Box::new(Type::Int)),
            Type::Map(Box::new(Type::String), Box::new(Type::Int)),
            Type::Struct("Point".into()),
            Type::Class("Widget".into()),
            Type::Enum("Color".into()),
            Type::Interface("Drawable".into()),
            Type::Optional(Box::new(Type::Int)),
            Type::Tuple(vec![Type::Int, Type::String]),
            Type::Result {
                ok_type: Box::new(Type::Int),
                err_type: Box::new(Type::String),
            },
            Type::Function {
                params: vec![Type::Int],
                return_type: Box::new(Type::Int),
                required_params: 1,
            },
            Type::Any,
            Type::Null,
            Type::TypeParam("T".into()),
            Type::Unknown,
        ] {
            assert!(
                matches!(
                    extern_abi_type(&unsupported, types::I64),
                    Err(CodegenError::Unsupported { .. })
                ),
                "expected Unsupported for `{}`",
                unsupported.display_name()
            );
        }
    }
}

//! Declarations for the symbols exported by `liblira_rt` and `lira_native_runtime`.
//!
//! The tables here are the single source of truth on the Rust side for both
//! Cranelift call signatures and JIT symbol registration; they must stay in
//! step with `runtime/lira_rt.h`. A mismatch would be a silent ABI break, so
//! the JIT registers the exact list produced here and the linker checks it
//! again for AOT builds.

use cranelift_codegen::ir::{types, AbiParam, Signature, Type as ClifType};
use cranelift_codegen::isa::CallConv;
use lirac::checker::Type;

use crate::error::{CodegenError, CodegenResult};

/// Parameter and result shapes of a runtime entry point.
///
/// `P` stands for "pointer", resolved against the target's pointer width.
#[derive(Debug, Clone, Copy)]
enum Ty {
    I8,
    I32,
    I64,
    F64,
    P,
}

impl Ty {
    fn clif(self, pointer_ty: ClifType) -> ClifType {
        match self {
            Ty::I8 => types::I8,
            Ty::I32 => types::I32,
            Ty::I64 => types::I64,
            Ty::F64 => types::F64,
            Ty::P => pointer_ty,
        }
    }
}

/// Lira-visible types a built-in can take or return.
///
/// Everything here is expressed in the language's own types, so the lowering
/// pass can coerce each argument to the declared type and hand the result back
/// without a per-builtin special case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sig {
    Int,
    Float,
    Bool,
    Str,
    /// `[string]`
    StrArray,
    /// `[int]`
    IntArray,
    /// The uniform native array returned by HTTP builtins. Tuple typing keeps
    /// the status and body slots statically distinct at each literal index.
    HttpResponse,
    /// An opaque handle — a channel, or a value the backend does not model.
    Any,
    Void,
}

impl Sig {
    /// The checker type a builtin argument is coerced to before the call.
    pub fn lira_type(self) -> Type {
        match self {
            Sig::Int => Type::Int,
            Sig::Float => Type::Float,
            Sig::Bool => Type::Bool,
            Sig::Str => Type::String,
            Sig::StrArray => Type::Array(Box::new(Type::String)),
            Sig::IntArray => Type::Array(Box::new(Type::Int)),
            Sig::HttpResponse => Type::Tuple(vec![Type::Int, Type::String]),
            Sig::Any => Type::Any,
            Sig::Void => Type::Void,
        }
    }

    fn abi(self) -> Option<Ty> {
        match self {
            Sig::Int => Some(Ty::I64),
            Sig::Float => Some(Ty::F64),
            Sig::Bool => Some(Ty::I8),
            Sig::Str | Sig::StrArray | Sig::IntArray | Sig::HttpResponse | Sig::Any => Some(Ty::P),
            Sig::Void => None,
        }
    }
}

/// A built-in function callable from Lira source, and the runtime symbol that
/// implements it.
///
/// The bytecode VM reaches these through numbered syscalls; native code calls
/// them directly. Both must agree on behaviour — the parity tests are what hold
/// that line.
pub struct Builtin {
    pub name: &'static str,
    pub symbol: &'static str,
    pub params: &'static [Sig],
    pub ret: Sig,
}

/// Declare Lira built-ins once, generating both [`BUILTINS`] (for Cranelift
/// lowering and signatures) and `builtin_jit_symbols` (for JIT address
/// registration).
///
/// Each entry specifies `c <symbol>` for symbols exported by `liblira_rt` or
/// `rust <symbol>` for symbols exported by `lira_native_runtime`.
macro_rules! define_builtins {
    ($(($name:literal, $origin:ident $symbol:ident, [$($param:ident),*], $ret:ident)),* $(,)?) => {
        pub const BUILTINS: &[Builtin] = &[
            $(Builtin {
                name: $name,
                symbol: stringify!($symbol),
                params: &[$(Sig::$param),*],
                ret: Sig::$ret,
            }),*
        ];

        fn builtin_jit_symbols() -> Vec<(&'static str, *const u8)> {
            vec![
                $((stringify!($symbol), define_builtins!(@addr $origin $symbol))),*
            ]
        }
    };
    (@addr c $symbol:ident) => {{
        extern "C" {
            fn $symbol();
        }
        $symbol as *const u8
    }};
    (@addr rust $symbol:ident) => {
        lira_native_runtime::$symbol as *const u8
    };
}

define_builtins! {
    // ---- Math -----------------------------------------------------------
    // `sqrt`, `abs`, `floor`, `ceil` and `trunc` are lowered to Cranelift
    // instructions instead and never reach this table.
    ("pow", c lira_rt_math_pow, [Float, Float], Float),
    ("exp", c lira_rt_math_exp, [Float], Float),
    ("ln", c lira_rt_math_ln, [Float], Float),
    ("log10", c lira_rt_math_log10, [Float], Float),
    ("log2", c lira_rt_math_log2, [Float], Float),
    ("sin", c lira_rt_math_sin, [Float], Float),
    ("cos", c lira_rt_math_cos, [Float], Float),
    ("tan", c lira_rt_math_tan, [Float], Float),
    ("asin", c lira_rt_math_asin, [Float], Float),
    ("acos", c lira_rt_math_acos, [Float], Float),
    ("atan", c lira_rt_math_atan, [Float], Float),
    ("atan2", c lira_rt_math_atan2, [Float, Float], Float),
    ("sinh", c lira_rt_math_sinh, [Float], Float),
    ("cosh", c lira_rt_math_cosh, [Float], Float),
    ("tanh", c lira_rt_math_tanh, [Float], Float),
    ("round", c lira_rt_math_round, [Float], Float),

    // ---- Strings --------------------------------------------------------
    ("str_char_code", c lira_rt_str_char_code, [Str, Int], Int),
    ("str_from_char_code", c lira_rt_str_from_char_code, [Int], Str),
    ("str_to_upper", c lira_rt_str_to_upper, [Str], Str),
    ("str_to_lower", c lira_rt_str_to_lower, [Str], Str),
    ("str_substring", c lira_rt_str_substring, [Str, Int, Int], Str),
    ("str_index_of", c lira_rt_str_index_of, [Str, Str], Int),
    ("str_split", c lira_rt_str_split, [Str, Str], StrArray),
    ("str_trim", c lira_rt_str_trim, [Str], Str),
    ("str_trim_start", c lira_rt_str_trim_start, [Str], Str),
    ("str_trim_end", c lira_rt_str_trim_end, [Str], Str),

    // ---- Time -----------------------------------------------------------
    ("time_ms", c lira_rt_time_ms, [], Int),
    ("time_secs", c lira_rt_time_secs, [], Int),
    ("time_micros", c lira_rt_time_micros, [], Int),
    ("time_nanos", c lira_rt_time_nanos, [], Int),
    ("sleep", c lira_rt_sleep, [Int], Void),
    ("time_format_iso", c lira_rt_time_format_iso, [Int], Str),
    ("time_parse_iso", c lira_rt_time_parse_iso, [Str], Int),
    ("time_timezone_offset", c lira_rt_time_timezone_offset, [], Int),
    ("time_components", c lira_rt_time_components, [Int], IntArray),
    (
        "time_from_components",
        c lira_rt_time_from_components,
        [Int, Int, Int, Int, Int, Int],
        Int
    ),
    ("time_format", c lira_rt_time_format, [Int, Str], Str),

    // ---- Random ---------------------------------------------------------
    ("random", c lira_rt_random, [], Float),
    ("random_int", c lira_rt_random_int, [Int, Int], Int),

    // ---- Environment ----------------------------------------------------
    ("env_get", c lira_rt_env_get, [Str], Str),
    ("env_set", c lira_rt_env_set, [Str, Str], Bool),
    ("env_remove", c lira_rt_env_remove, [Str], Bool),
    ("env_has", c lira_rt_env_has, [Str], Bool),
    ("env_args", c lira_rt_env_args, [], StrArray),
    ("env_all", c lira_rt_env_all, [], StrArray),
    ("env_keys", c lira_rt_env_keys, [], StrArray),
    ("env_exe", c lira_rt_env_exe, [], Str),
    ("env_temp_dir", c lira_rt_env_temp_dir, [], Str),
    ("env_home_dir", c lira_rt_env_home_dir, [], Str),

    // ---- Files ----------------------------------------------------------
    ("file_open", c lira_rt_file_open, [Str, Int], Int),
    ("file_read", c lira_rt_file_read, [Int, Int], Str),
    ("file_write", c lira_rt_file_write, [Int, Str], Int),
    ("file_close", c lira_rt_file_close, [Int], Bool),
    ("file_exists", c lira_rt_file_exists, [Str], Bool),
    ("file_size", c lira_rt_file_size, [Str], Int),
    ("file_seek", c lira_rt_file_seek, [Int, Int, Int], Int),

    // ---- Filesystem -----------------------------------------------------
    ("getcwd", c lira_rt_getcwd, [], Str),
    ("chdir", c lira_rt_chdir, [Str], Bool),
    ("mkdir", c lira_rt_mkdir, [Str], Bool),
    ("mkdir_all", c lira_rt_mkdir_all, [Str], Bool),
    ("rmdir", c lira_rt_rmdir, [Str], Bool),
    ("remove", c lira_rt_remove, [Str], Bool),
    ("remove_all", c lira_rt_remove_all, [Str], Bool),
    ("listdir", c lira_rt_listdir, [Str], StrArray),
    ("is_dir", c lira_rt_is_dir, [Str], Bool),
    ("is_file", c lira_rt_is_file, [Str], Bool),
    ("rename", c lira_rt_rename, [Str, Str], Bool),
    ("copy", c lira_rt_copy, [Str, Str], Bool),

    // ---- Regular expressions -------------------------------------------
    ("regex_match", rust lira_rt_regex_match, [Str, Str], Bool),
    ("regex_find", rust lira_rt_regex_find, [Str, Str], Str),
    ("regex_find_all", rust lira_rt_regex_find_all, [Str, Str], StrArray),
    ("regex_replace", rust lira_rt_regex_replace, [Str, Str, Str], Str),
    ("regex_replace_all", rust lira_rt_regex_replace_all, [Str, Str, Str], Str),
    ("regex_split", rust lira_rt_regex_split, [Str, Str], StrArray),
    ("regex_captures", rust lira_rt_regex_captures, [Str, Str], StrArray),
    ("regex_is_valid", rust lira_rt_regex_is_valid, [Str], Bool),

    // ---- Encoding -------------------------------------------------------
    ("base64_encode", c lira_rt_base64_encode, [Str], Str),
    ("base64_decode", c lira_rt_base64_decode, [Str], Str),
    ("base64_encode_url", c lira_rt_base64_encode_url, [Str], Str),
    ("base64_decode_url", c lira_rt_base64_decode_url, [Str], Str),
    ("url_encode", c lira_rt_url_encode, [Str], Str),
    ("url_decode", c lira_rt_url_decode, [Str], Str),

    // ---- Hashing --------------------------------------------------------
    ("md5", c lira_rt_md5, [Str], Str),
    ("sha1", c lira_rt_sha1, [Str], Str),
    ("sha256", c lira_rt_sha256, [Str], Str),
    ("sha512", c lira_rt_sha512, [Str], Str),

    // ---- UUID -----------------------------------------------------------
    ("uuid_v4", c lira_rt_uuid_v4, [], Str),
    ("uuid_v7", c lira_rt_uuid_v7, [], Str),
    ("uuid_is_valid", c lira_rt_uuid_is_valid, [Str], Bool),
    ("uuid_nil", c lira_rt_uuid_nil, [], Str),

    // ---- Network --------------------------------------------------------
    ("tcp_connect", c lira_rt_tcp_connect, [Str, Int], Int),
    ("tcp_write", c lira_rt_tcp_write, [Int, Str], Int),
    ("tcp_read", c lira_rt_tcp_read, [Int, Int], Str),
    ("tcp_close", c lira_rt_tcp_close, [Int], Bool),
    ("dns_lookup", c lira_rt_dns_lookup, [Str], Str),

    // ---- JSON ----------------------------------------------------------
    ("json_parse", rust lira_rt_json_parse, [Str], Any),
    ("json_stringify", rust lira_rt_json_stringify, [Any], Str),
    ("json_pretty", rust lira_rt_json_stringify_pretty, [Any], Str),

    // ---- HTTP ----------------------------------------------------------
    ("http_get", rust lira_rt_http_get, [Str], HttpResponse),
    ("http_post", rust lira_rt_http_post, [Str, Str, Str], HttpResponse),
    ("http_request", rust lira_rt_http_request, [Str, Str, Str, Str], HttpResponse),
}

/// Look up a built-in by the name it has in Lira source.
pub fn builtin(name: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|b| b.name == name)
}

extern "C" {
    /// Runs `entry` as fiber 0 and returns once no fiber can make progress.
    pub(crate) fn lira_rt_boot(entry: extern "C" fn(*mut u8), env: *mut u8) -> i32;
    /// Triggers a garbage collection cycle.
    pub(crate) fn lira_rt_collect();
    /// Drops all registered global root slots.
    pub(crate) fn lira_gc_unregister_all_root_slots();
    /// Checks that no try-allocation path leaked an uncommitted reservation.
    pub(crate) fn lira_gc_validate_no_reservations() -> i32;
    /// Allocates a GC-managed native string copied from `bytes[..len]`.
    pub(crate) fn lira_rt_str_new(
        bytes: *const std::ffi::c_char,
        len: i64,
    ) -> *mut crate::abi::LiraStr;
}

/// Declare low-level runtime entry points once, generating both `RUNTIME` (for
/// Cranelift signatures) and `runtime_jit_symbols` (for JIT address
/// registration).
///
/// Entries marked `typed` reuse the properly typed `extern "C"` declaration
/// above so Rust callers and Cranelift share one declaration without clashing.
macro_rules! define_runtime {
    ($(($origin:ident $symbol:ident, [$($param:ident),*], $ret:tt)),* $(,)?) => {
        const RUNTIME: &[(&str, &[Ty], Option<Ty>)] = &[
            $((
                stringify!($symbol),
                &[$(Ty::$param),*],
                define_runtime!(@ret $ret),
            )),*
        ];

        fn runtime_jit_symbols() -> Vec<(&'static str, *const u8)> {
            vec![
                $((stringify!($symbol), define_runtime!(@addr $origin $symbol))),*
            ]
        }
    };
    (@ret None) => { None };
    (@ret $ty:ident) => { Some(Ty::$ty) };
    (@addr c $symbol:ident) => {{
        extern "C" {
            fn $symbol();
        }
        $symbol as *const u8
    }};
    (@addr typed $symbol:ident) => {
        $symbol as *const u8
    };
}

define_runtime! {
    (c lira_rt_alloc, [I64, I32], P),
    (c lira_rt_abort, [P], None),
    // Struct value copies share one context across all generated layout
    // helpers. The context memoizes source and destination pointers so
    // recursive values preserve cycles instead of recursing forever.
    (c lira_rt_copy_ctx_new, [], P),
    (c lira_rt_copy_ctx_free, [P], None),
    (c lira_rt_copy_ctx_lookup, [P, P], P),
    (c lira_rt_copy_ctx_insert, [P, P, P], None),
    // Strings
    (typed lira_rt_str_new, [P, I64], P),
    (c lira_rt_str_concat, [P, P], P),
    (c lira_rt_str_len, [P], I64),
    (c lira_rt_str_index, [P, I64], P),
    (c lira_rt_str_eq, [P, P], I8),
    (c lira_rt_str_cmp, [P, P], I64),
    (c lira_rt_int_to_str, [I64], P),
    (c lira_rt_str_to_int, [P], I64),
    (c lira_rt_float_to_str, [F64], P),
    (c lira_rt_bool_to_str, [I8], P),
    // Uniformly boxed dynamic values (`Any`).
    (c lira_rt_any_null, [], P),
    (c lira_rt_any_box_bool, [I8], P),
    (c lira_rt_any_box_int, [I64], P),
    (c lira_rt_any_box_float, [F64], P),
    (c lira_rt_any_box_string, [P], P),
    (c lira_rt_any_box_array, [P], P),
    (c lira_rt_any_box_array_typed, [P, P], P),
    (c lira_rt_any_box_map, [P], P),
    (c lira_rt_any_box_map_typed, [P, P], P),
    (c lira_rt_any_box_object, [P], P),
    (c lira_rt_any_box_object_typed, [P, P], P),
    (c lira_rt_any_box_function, [P], P),
    (c lira_rt_any_box_function_typed, [P, P], P),
    (c lira_rt_any_box_channel, [P], P),
    (c lira_rt_any_box_channel_typed, [P, P], P),
    (c lira_rt_any_box_fiber, [I64], P),
    (c lira_rt_any_box_ref, [P], P),
    (c lira_rt_any_box_optional, [P, P], P),
    (c lira_rt_interface_new, [I64, P], P),
    (c lira_rt_interface_is, [P, P], I8),
    (c lira_rt_interface_spec, [P], P),
    (c lira_rt_interface_payload, [P, I32], I64),
    (c lira_rt_interface_method_slot, [P, I32], P),
    (c lira_rt_any_box_interface, [P], P),
    (c lira_rt_any_unbox_interface, [P, P], P),
    (c lira_rt_any_from_slot, [I64], P),
    (c lira_rt_any_copy, [P], P),
    (c lira_rt_any_unbox_bool, [P], I8),
    (c lira_rt_any_unbox_int, [P], I64),
    (c lira_rt_any_unbox_float, [P], F64),
    (c lira_rt_any_unbox_string, [P], P),
    (c lira_rt_any_unbox_array, [P], P),
    (c lira_rt_any_unbox_map, [P, P], P),
    (c lira_rt_any_unbox_ref, [P], P),
    (c lira_rt_any_unbox_function, [P], P),
    (c lira_rt_any_unbox_function_typed, [P, P], P),
    (c lira_rt_any_unbox_channel, [P], P),
    (c lira_rt_any_unbox_channel_typed, [P, P], P),
    (c lira_rt_any_unbox_object_typed, [P, P], P),
    (c lira_rt_any_unbox_optional, [P, P], P),
    (c lira_rt_any_cast_int, [P], I64),
    (c lira_rt_any_cast_float, [P], F64),
    (c lira_rt_any_cast_bool, [P], I8),
    (c lira_rt_any_truthy, [P], I8),
    (c lira_rt_any_to_string, [P], P),
    (c lira_rt_any_len, [P], I64),
    (c lira_rt_any_object_len, [P], I64),
    (c lira_rt_any_object_key_at, [P, I64], P),
    (c lira_rt_any_index, [P, P], P),
    (c lira_rt_any_array_at, [P, I64], P),
    (c lira_rt_any_object_at, [P, P], P),
    (c lira_rt_any_set, [P, P, P], None),
    (c lira_rt_any_push, [P, P], None),
    (c lira_rt_any_pop, [P], P),
    (c lira_rt_any_binary, [I64, P, P], P),
    (c lira_rt_any_compare, [I64, P, P], I8),
    (c lira_rt_any_neg, [P], P),
    (c lira_rt_any_bit_not, [P], P),
    (c lira_rt_any_is, [P, I64], I8),
    (c lira_rt_any_is_typed, [P, P], I8),
    // Printing
    (c lira_rt_print_str, [P], None),
    (c lira_rt_println_str, [P], None),
    (c lira_rt_print_int, [I64], None),
    (c lira_rt_println_int, [I64], None),
    (c lira_rt_print_float, [F64], None),
    (c lira_rt_println_float, [F64], None),
    (c lira_rt_print_bool, [I8], None),
    (c lira_rt_println_bool, [I8], None),
    // Arrays
    (c lira_rt_array_new, [I64], P),
    (c lira_rt_array_push, [P, I64], None),
    (c lira_rt_array_pop, [P], I64),
    (c lira_rt_array_get, [P, I64], I64),
    (c lira_rt_array_set, [P, I64, I64], None),
    (c lira_rt_array_len, [P], I64),
    // Maps
    (c lira_rt_map_new, [], P),
    (c lira_rt_map_set, [P, P, I64], None),
    (c lira_rt_map_get, [P, P], I64),
    (c lira_rt_map_has, [P, P], I8),
    (c lira_rt_map_len, [P], I64),
    (c lira_rt_map_keys, [P], P),
    // Arithmetic that needs a trap check
    (c lira_rt_idiv, [I64, I64], I64),
    (c lira_rt_imod, [I64, I64], I64),
    (c lira_rt_udiv, [I64, I64], I64),
    (c lira_rt_umod, [I64, I64], I64),
    (c lira_rt_ipow, [I64, I64], I64),
    (c lira_rt_math_fmod, [F64, F64], F64),
    // Fibers and channels
    (typed lira_rt_boot, [P, P], I32),
    // Handed argc/argv by the generated `main` so `env_args` can report them.
    (c lira_rt_set_args, [I32, P], None),
    (c lira_rt_spawn, [P, P], I64),
    (c lira_rt_yield, [], None),
    (c lira_rt_select_block, [], None),
    (c lira_rt_select, [P, I64, P], I64),
    (c lira_rt_fiber_id, [], I64),
    (c lira_rt_chan_new, [I64], P),
    (c lira_rt_chan_send, [P, I64], None),
    (c lira_rt_chan_recv, [P], I64),
    (c lira_rt_chan_close, [P], None),
    // Non-blocking forms, used by `select`.
    (c lira_rt_chan_try_recv, [P, P], I8),
    (c lira_rt_chan_try_send, [P, I64], I8),
    (typed lira_rt_collect, [], None),
    (c lira_gc_register_root_slot, [P], None),
    (typed lira_gc_unregister_all_root_slots, [], None),
}

/// Build the Cranelift signature of a runtime symbol.
pub fn signature(
    name: &str,
    call_conv: CallConv,
    pointer_ty: ClifType,
) -> CodegenResult<Signature> {
    let (params, ret): (Vec<Ty>, Option<Ty>) =
        if let Some((_, params, ret)) = RUNTIME.iter().find(|(sym, _, _)| *sym == name) {
            (params.to_vec(), *ret)
        } else if let Some(builtin) = BUILTINS.iter().find(|b| b.symbol == name) {
            (
                builtin.params.iter().filter_map(|p| p.abi()).collect(),
                builtin.ret.abi(),
            )
        } else {
            return Err(CodegenError::internal(format!(
                "unknown runtime symbol `{}`",
                name
            )));
        };

    let mut sig = Signature::new(call_conv);
    for param in params {
        sig.params.push(AbiParam::new(param.clif(pointer_ty)));
    }
    if let Some(ret) = ret {
        sig.returns.push(AbiParam::new(ret.clif(pointer_ty)));
    }
    Ok(sig)
}

/// Every runtime symbol the backend may reference.
pub fn symbol_names() -> impl Iterator<Item = &'static str> {
    RUNTIME
        .iter()
        .map(|(name, _, _)| *name)
        .chain(BUILTINS.iter().map(|b| b.symbol))
}

/// Every `(symbol_name, address)` pair the JIT registers with Cranelift,
/// derived directly from the `RUNTIME` and `BUILTINS` tables.
pub(crate) fn jit_symbols() -> Vec<(&'static str, *const u8)> {
    let mut symbols = runtime_jit_symbols();
    symbols.extend(builtin_jit_symbols());
    symbols
}

/// Object kind tags stored in `LiraHeader.kind`. Mirrors `enum LiraKind`.
pub const KIND_STRING: i64 = 1;
pub const KIND_ARRAY: i64 = 2;
pub const KIND_STRUCT: i64 = 3;
pub const KIND_ENUM: i64 = 4;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_resolve_pointer_width() {
        let sig = signature("lira_rt_str_concat", CallConv::SystemV, types::I64).unwrap();
        assert_eq!(sig.params.len(), 2);
        assert_eq!(sig.returns.len(), 1);
        assert_eq!(sig.returns[0].value_type, types::I64);
    }

    #[test]
    fn void_runtime_calls_have_no_results() {
        let sig = signature("lira_rt_println_int", CallConv::SystemV, types::I64).unwrap();
        assert!(sig.returns.is_empty());
    }

    #[test]
    fn unknown_symbols_are_an_internal_error() {
        assert!(signature("lira_rt_nope", CallConv::SystemV, types::I64).is_err());
    }

    #[test]
    fn builtin_signatures_follow_their_declared_types() {
        let sig = signature("lira_rt_str_substring", CallConv::SystemV, types::I64).unwrap();
        assert_eq!(sig.params.len(), 3);
        assert_eq!(sig.returns.len(), 1);

        let void = signature("lira_rt_sleep", CallConv::SystemV, types::I64).unwrap();
        assert!(void.returns.is_empty());
    }

    #[test]
    fn builtin_names_and_symbols_are_unique() {
        let mut names: Vec<&str> = BUILTINS.iter().map(|b| b.name).collect();
        names.sort_unstable();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count, "duplicate built-in name");

        let mut symbols: Vec<&str> = BUILTINS.iter().map(|b| b.symbol).collect();
        symbols.sort_unstable();
        let count = symbols.len();
        symbols.dedup();
        assert_eq!(symbols.len(), count, "duplicate runtime symbol");
    }
}

#[cfg(test)]
mod checker_parity {
    use super::*;
    use lirac::checker::TypeEnv;

    /// The native ABI has to agree with the types the checker hands the program.
    ///
    /// A mismatch would not be caught anywhere else: the checker would type
    /// `str_split(...)` as `[string]` while the backend called a symbol
    /// returning something else, and the result would be a wrong value rather
    /// than a compile error.
    #[test]
    fn every_builtin_matches_the_checkers_declared_signature() {
        let env = TypeEnv::new();
        let mut problems = Vec::new();

        for builtin in BUILTINS {
            let Some(symbol) = env.lookup(builtin.name) else {
                problems.push(format!("`{}` is not a checker built-in", builtin.name));
                continue;
            };
            let Type::Function {
                params,
                return_type,
                ..
            } = &symbol.ty
            else {
                problems.push(format!("`{}` is not a function", builtin.name));
                continue;
            };

            if params.len() != builtin.params.len() {
                problems.push(format!(
                    "`{}` takes {} argument(s) in the checker, {} here",
                    builtin.name,
                    params.len(),
                    builtin.params.len()
                ));
                continue;
            }
            for (index, (checked, declared)) in params.iter().zip(builtin.params).enumerate() {
                if !compatible(checked, declared.lira_type()) {
                    problems.push(format!(
                        "`{}` argument {}: checker says `{}`, the backend passes `{}`",
                        builtin.name,
                        index,
                        checked.display_name(),
                        declared.lira_type().display_name()
                    ));
                }
            }
            if !compatible(return_type, builtin.ret.lira_type()) {
                problems.push(format!(
                    "`{}` returns `{}` in the checker, `{}` here",
                    builtin.name,
                    return_type.display_name(),
                    builtin.ret.lira_type().display_name()
                ));
            }
        }

        assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    }

    /// Whether the backend's declared type can stand in for the checker's.
    ///
    /// `Any` matches anything by construction, and `T?` is the same pointer as
    /// `T` at run time — `env_get` is declared `string?` and handled as a
    /// string.
    fn compatible(checked: &Type, declared: Type) -> bool {
        if matches!(checked, Type::Any) || matches!(declared, Type::Any) {
            return true;
        }
        if let Type::Optional(inner) = checked {
            return compatible(inner, declared);
        }
        *checked == declared
    }
}

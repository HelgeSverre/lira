//! Shared C-runtime FFI declarations and ABI boundary helpers.
//!
//! All native runtime modules (`lib.rs`, `http.rs`, `json.rs`) go through this
//! module for C-runtime symbols, string borrowing/allocation, and panic
//! reporting so layout checks and non-allocating panic paths stay in one place.

use crate::{LiraAny, LiraArray, LiraStr};
use std::ffi::{c_char, c_void, CStr};
use std::slice;
use std::str;

pub(crate) const LIRA_KIND_STRING: u32 = 1;
pub(crate) const MAX_ABI_BYTES: i64 = isize::MAX as i64 - 24;

extern "C" {
    pub(crate) fn lira_rt_str_new(bytes: *const c_char, len: i64) -> *mut LiraStr;
    pub(crate) fn lira_rt_array_new(cap: i64) -> *mut LiraArray;
    pub(crate) fn lira_rt_array_push(array: *mut LiraArray, value: i64);
    pub(crate) fn lira_rt_array_len(array: *const LiraArray) -> i64;
    pub(crate) fn lira_rt_array_get(array: *const LiraArray, index: i64) -> i64;
    pub(crate) fn lira_rt_panic(message: *const c_char);

    pub(crate) fn lira_rt_map_new() -> *mut c_void;
    pub(crate) fn lira_rt_map_set(map: *mut c_void, key: *mut LiraStr, value: i64);
    pub(crate) fn lira_rt_map_len(map: *mut c_void) -> i64;
    pub(crate) fn lira_rt_map_keys(map: *mut c_void) -> *mut LiraArray;

    pub(crate) fn lira_rt_any_null() -> *mut LiraAny;
    pub(crate) fn lira_rt_any_box_bool(value: i8) -> *mut LiraAny;
    pub(crate) fn lira_rt_any_box_int(value: i64) -> *mut LiraAny;
    pub(crate) fn lira_rt_any_box_float(value: f64) -> *mut LiraAny;
    pub(crate) fn lira_rt_any_box_string(value: *mut LiraStr) -> *mut LiraAny;
    pub(crate) fn lira_rt_any_box_array(value: *mut LiraArray) -> *mut LiraAny;
    pub(crate) fn lira_rt_any_box_map(value: *mut c_void) -> *mut LiraAny;
    pub(crate) fn lira_rt_any_array_at(value: *const LiraAny, index: i64) -> *mut LiraAny;
    pub(crate) fn lira_rt_any_object_at(value: *const LiraAny, key: *const LiraStr)
        -> *mut LiraAny;

    pub(crate) fn lira_rt_io_submit_current(
        work: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32,
        arg: *mut c_void,
        destroy_arg: unsafe extern "C" fn(*mut c_void),
        complete: unsafe extern "C" fn(*mut c_void, u64, *mut c_void, i32, *mut c_void),
        destroy_result: unsafe extern "C" fn(*mut c_void),
    ) -> i8;
    pub(crate) fn lira_rt_io_wake(owner: *mut c_void, generation: u64, status: i32) -> i8;
    pub(crate) fn lira_io_cancelled() -> i32;
    pub(crate) fn lira_io_test_fail_result_alloc(name: *const c_char) -> i32;
}

/// Borrow a UTF-8 string supplied by the native ABI.
///
/// # Safety
///
/// `value` must point to a live `LiraStr` allocation whose flexible tail has
/// at least `len` bytes. The generated runtime owns those allocations and
/// keeps them live for the duration of each call.
pub(crate) unsafe fn read_str<'a>(value: *const LiraStr) -> Option<&'a str> {
    if value.is_null() || !(value as usize).is_multiple_of(std::mem::align_of::<LiraStr>()) {
        return None;
    }
    // Reject malformed headers and lengths before pointer arithmetic to prevent
    // integer overflow and impossible slices at the ABI boundary.
    let string = &*value;
    if string.hdr.kind != LIRA_KIND_STRING || !(0..=MAX_ABI_BYTES).contains(&string.len) {
        return None;
    }
    let bytes = slice::from_raw_parts(string.data.as_ptr(), string.len as usize);
    str::from_utf8(bytes).ok()
}

/// Allocate a new native `LiraStr` owned by the C runtime.
///
/// # Safety
///
/// Must be called on a thread with an initialized native runtime.
pub(crate) unsafe fn new_str(value: &str) -> *mut LiraStr {
    // `str` is UTF-8 and remains borrowed until the helper returns.
    lira_rt_str_new(value.as_ptr().cast::<c_char>(), value.len() as i64)
}

/// Report a fatal runtime error to the C runtime without heap allocation.
///
/// Accepting `&CStr` avoids allocating a temporary `Vec<u8>` right before
/// `lira_rt_panic` abandons the fiber stack.
///
/// # Safety
///
/// `lira_rt_panic` must be linked and callable from the current thread.
pub(crate) unsafe fn panic_runtime(message: &CStr) {
    lira_rt_panic(message.as_ptr());
}

/// Report a fatal runtime error and guarantee divergence even if a test double
/// returns from `lira_rt_panic`.
///
/// # Safety
///
/// `lira_rt_panic` must be linked and callable from the current thread.
pub(crate) unsafe fn panic_runtime_abort(message: &CStr) -> ! {
    panic_runtime(message);
    // The bundled C runtime terminates. Aborting here also prevents an
    // embedding test implementation from allowing unwinding across FFI.
    std::process::abort()
}

/// Report an invalid `LiraStr` pointer at the ABI boundary.
pub(crate) fn invalid_abi() {
    // Invalid pointers are an ABI violation, not a user-level error.
    unsafe { panic_runtime(c"invalid Lira string") }
}

/// Report an invalid ABI pointer and diverge.
pub(crate) fn invalid_abi_abort(message: &CStr) -> ! {
    unsafe { panic_runtime_abort(message) }
}

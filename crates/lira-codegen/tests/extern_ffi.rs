//! End-to-end JIT and AOT tests for `extern fn` host FFI in `lira-codegen`.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::Mutex;

use lira_codegen::abi::{alloc_lira_str, read_lira_str, LiraStr};
use lira_codegen::{
    build_native, build_native_with_link_inputs, extern_c_symbol_name,
    jit_run_in_process_with_host_symbols, CodegenError,
};

fn scratch_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "lira-extern-ffi-{label}-{}-{id}",
        std::process::id()
    ))
}

fn c_compiler() -> String {
    std::env::var("LIRA_CC")
        .or_else(|_| std::env::var("CC"))
        .unwrap_or_else(|_| "cc".to_string())
}

#[test]
fn jit_extern_fn_scalars_namespaced_and_host_attribute() {
    static PING_COUNT: AtomicI64 = AtomicI64::new(0);
    static LAST_CODE: AtomicI64 = AtomicI64::new(0);

    extern "C" fn host_add(a: i64, b: i64) -> i64 {
        a + b
    }

    extern "C" fn scale_add(base: f64, delta: f64, scale: f64) -> f64 {
        (base + delta) * scale
    }

    extern "C" fn demo_ping(code: i64) {
        PING_COUNT.fetch_add(1, Ordering::SeqCst);
        LAST_CODE.store(code, Ordering::SeqCst);
    }

    extern "C" fn choose(flag: i8, a: i64, b: i64) -> i64 {
        if flag != 0 {
            a
        } else {
            b
        }
    }

    // Intentionally return a non-1 non-zero byte (42) to verify bool
    // normalization at the native FFI boundary.
    extern "C" fn is_positive_raw(x: i64) -> i8 {
        if x > 0 {
            42
        } else {
            0
        }
    }

    extern "C" fn combine_ints(a: i64, b: i64, ch: i64) -> i64 {
        a * 1000 + b * 10 + ch
    }

    let source = r#"
extern fn host_add(a: int, b: int) -> int
@host("math.scale_add")
extern fn scale_add(base: float, delta: float, scale: float) -> float
extern "demo.ping" fn ping(code: int)
extern "logic.choose" fn choose(flag: bool, a: int, b: int) -> int
extern "logic.is_positive_raw" fn is_positive_raw(x: int) -> bool
extern "bits.combine" fn combine_ints(a: int32, b: uint8, ch: char) -> int64

fn main() {
    assert(host_add(19, 23) == 42)
    assert(scale_add(1.5, 2.5, 3) == 12.0)

    ping(7)
    ping(99)

    assert(choose(true, 11, 22) == 11)
    assert(choose(false, 11, 22) == 22)

    let pos = is_positive_raw(5)
    let neg = is_positive_raw(-3)
    assert(pos == true)
    assert(!pos == false)
    assert((pos as int) == 1)
    assert(neg == false)
    assert((neg as int) == 0)

    let a: int32 = 4
    let b: uint8 = 2
    let combined = combine_ints(a, b, 'A')
    assert(combined == 4085)
}
"#;

    PING_COUNT.store(0, Ordering::SeqCst);
    LAST_CODE.store(0, Ordering::SeqCst);

    // Register `demo.ping` via its pre-mangled C symbol name to prove both
    // dotted host names and pre-mangled C names work interchangeably.
    let status = jit_run_in_process_with_host_symbols(
        "jit_scalars.li",
        source,
        &[
            ("host_add", host_add as *const u8),
            ("math.scale_add", scale_add as *const u8),
            (&extern_c_symbol_name("demo.ping"), demo_ping as *const u8),
            ("logic.choose", choose as *const u8),
            ("logic.is_positive_raw", is_positive_raw as *const u8),
            ("bits.combine", combine_ints as *const u8),
        ],
    )
    .expect("JIT execution with scalar extern fns should succeed");

    assert_eq!(status, 0);
    assert_eq!(PING_COUNT.load(Ordering::SeqCst), 2);
    assert_eq!(LAST_CODE.load(Ordering::SeqCst), 99);
}

#[test]
fn jit_extern_fn_named_default_args_first_class_values_and_spawn() {
    static RECORDED_SUM: AtomicI64 = AtomicI64::new(0);

    extern "C" fn weighted(a: i64, b: i64, weight: i64) -> i64 {
        (a + b) * weight
    }

    extern "C" fn record(value: i64) {
        RECORDED_SUM.fetch_add(value, Ordering::SeqCst);
    }

    extern "C" fn is_even(n: i64) -> i8 {
        if n % 2 == 0 {
            7
        } else {
            0
        }
    }

    let source = r#"
extern "calc.weighted" fn weighted(a: int, b: int = 10, weight: int = 3) -> int
extern "calc.record" fn record(value: int)
extern "calc.is_even" fn is_even(n: int) -> bool

fn apply3(f: fn(int, int, int) -> int, x: int, y: int, z: int) -> int {
    return f(x, y, z)
}

fn main() {
    // Positional + defaults + named reordering
    assert(weighted(2) == 36)
    assert(weighted(2, 4) == 18)
    assert(weighted(weight: 5, a: 4) == 70)

    // First-class function value (direct binding and higher-order parameter)
    let f = weighted
    assert(f(1, 2, 4) == 12)
    assert(apply3(weighted, 2, 3, 2) == 10)

    // First-class void extern fn
    let rec: fn(int) -> void = record
    rec(10)
    record(25)

    // First-class bool extern fn normalizes non-1 truthy host returns
    let check = is_even
    assert(check(4) == true)
    assert(check(3) == false)
    assert((check(4) as int) == 1)

    // Calling extern fn from inside a capturing lambda
    let bias = 5
    let lifted = |x: int| weighted(x, bias, 2)
    assert(lifted(3) == 16)

    // Spawning an extern fn directly onto a child fiber
    spawn record(100)
}
"#;

    RECORDED_SUM.store(0, Ordering::SeqCst);
    let status = jit_run_in_process_with_host_symbols(
        "jit_first_class.li",
        source,
        &[
            ("calc.weighted", weighted as *const u8),
            ("calc.record", record as *const u8),
            ("calc.is_even", is_even as *const u8),
        ],
    )
    .expect("JIT execution with defaults, first-class values, and spawn should succeed");

    assert_eq!(status, 0);
    assert_eq!(RECORDED_SUM.load(Ordering::SeqCst), 135);
}

#[test]
fn jit_extern_fn_string_params_and_return_values() {
    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

    extern "C" fn greet(prefix: *const LiraStr, name: *const LiraStr) -> *mut LiraStr {
        let prefix = unsafe { read_lira_str(prefix) }.expect("valid prefix LiraStr");
        let name = unsafe { read_lira_str(name) }.expect("valid name LiraStr");
        let formatted = format!("{prefix}, {name}!");
        LOG.lock().expect("log lock").push(formatted.clone());
        unsafe { alloc_lira_str(&formatted) }
    }

    extern "C" fn byte_len(text: *const LiraStr) -> i64 {
        let text = unsafe { read_lira_str(text) }.expect("valid text LiraStr");
        text.len() as i64
    }

    let source = r#"
extern "text.greet" fn greet(prefix: string, name: string) -> string
extern "text.byte_len" fn byte_len(text: string) -> int

fn main() {
    let dynamic_name = "caf" + "é"
    let msg = greet("Hello", dynamic_name)
    assert(msg == "Hello, café!")
    // Ensure returned LiraStr is GC-managed and survives collection cleanly.
    collect()
    assert(msg + "!" == "Hello, café!!")
    // UTF-8 byte length of "Hello, café!" is 13 ("é" is 2 bytes).
    assert(byte_len(msg) == 13)
    assert(byte_len("") == 0)

    let greeter: fn(string, string) -> string = greet
    assert(greeter("Hi", "Lira") == "Hi, Lira!")
}
"#;

    LOG.lock().expect("log lock").clear();
    let status = jit_run_in_process_with_host_symbols(
        "jit_strings.li",
        source,
        &[
            ("text.greet", greet as *const u8),
            ("text.byte_len", byte_len as *const u8),
        ],
    )
    .expect("JIT execution with string extern fns should succeed");

    assert_eq!(status, 0);
    assert_eq!(
        LOG.lock().expect("log lock").as_slice(),
        &["Hello, café!".to_string(), "Hi, Lira!".to_string()]
    );
}

#[test]
fn jit_extern_fn_supports_type_aliases_and_symbol_aliasing() {
    extern "C" fn dup_add(a: i64, b: i64) -> i64 {
        a + b
    }

    let source = r#"
type UserId = int
extern "math.dup" fn add_alias(x: UserId, y: UserId) -> UserId
extern "math.dup" fn add_plain(x: int, y: int) -> int

fn main() {
    assert(add_alias(10, 5) == 15)
    assert(add_plain(20, 22) == 42)
}
"#;

    let status = jit_run_in_process_with_host_symbols(
        "jit_aliases.li",
        source,
        &[("math.dup", dup_add as *const u8)],
    )
    .expect("extern fn with type aliases and shared host symbol should succeed");
    assert_eq!(status, 0);
}

#[test]
fn jit_extern_fn_missing_and_invalid_host_symbols_fail_cleanly() {
    // 1. Direct call to an unregistered extern fn fails before finalization.
    let err = jit_run_in_process_with_host_symbols(
        "missing_direct.li",
        r#"
extern "demo.missing" fn missing(x: int) -> int
let _ = missing(1)
"#,
        &[],
    )
    .expect_err("unregistered direct call must fail");
    assert!(
        err.contains("demo.missing")
            && err.contains("missing")
            && err.contains("lira_host_demo_missing"),
        "unexpected error: {err}"
    );

    // 2. First-class value reference to an unregistered extern fn also fails.
    let err = jit_run_in_process_with_host_symbols(
        "missing_value.li",
        r#"
extern "demo.missing_val" fn missing_val(x: int) -> int
let f = missing_val
let _ = f(1)
"#,
        &[],
    )
    .expect_err("unregistered first-class extern fn must fail");
    assert!(err.contains("demo.missing_val"), "unexpected error: {err}");

    // 3. Process-level libc symbols (like `exit`) must NOT resolve via dlsym
    //    unless explicitly registered in `host_symbols`.
    let err = jit_run_in_process_with_host_symbols(
        "no_dlsym_escape.li",
        r#"
extern fn exit(code: int)
exit(0)
"#,
        &[],
    )
    .expect_err("unregistered libc symbol must not escape via dlsym");
    assert!(
        err.contains("unresolved JIT host symbol `exit`"),
        "unexpected error: {err}"
    );

    // 4. Null function pointer is rejected up front.
    let err = jit_run_in_process_with_host_symbols(
        "null_ptr.li",
        "let x = 1",
        &[("demo.null_fn", std::ptr::null())],
    )
    .expect_err("null host symbol address must fail");
    assert!(err.contains("null"), "unexpected error: {err}");

    // 5. Attempting to override a built-in runtime symbol is rejected.
    extern "C" fn dummy() {}
    extern "C" fn dummy_other() {}
    let err = jit_run_in_process_with_host_symbols(
        "reserved_rt.li",
        "let x = 1",
        &[("lira_rt_alloc", dummy as *const u8)],
    )
    .expect_err("reserved runtime symbol override must fail");
    assert!(err.contains("reserved"), "unexpected error: {err}");

    // 6. Conflicting addresses for the same C symbol (dotted vs pre-mangled) fail cleanly.
    let err = jit_run_in_process_with_host_symbols(
        "conflict_addr.li",
        "let x = 1",
        &[
            ("demo.dup", dummy as *const u8),
            ("lira_host_demo_dup", dummy_other as *const u8),
        ],
    )
    .expect_err("conflicting addresses for same mapped C symbol must fail");
    assert!(
        err.contains("different addresses"),
        "unexpected error: {err}"
    );

    // 7. An unused extern fn declaration whose signature is valid does not
    //    require JIT registration.
    let status = jit_run_in_process_with_host_symbols(
        "unused_extern.li",
        r#"
extern "demo.unused" fn unused(x: int) -> int
let y = 1 + 2
assert(y == 3)
"#,
        &[],
    )
    .expect("unused extern fn must not fail JIT when unreferenced");
    assert_eq!(status, 0);
}

#[test]
fn jit_extern_fn_works_with_module_imports_globals_and_generics() {
    extern "C" fn host_inc(x: i64) -> i64 {
        x + 1
    }

    let dir = scratch_dir("imports");
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let result = (|| -> Result<(), String> {
        let mod_path = dir.join("host_api.li");
        let main_path = dir.join("main.li");
        std::fs::write(
            &mod_path,
            r#"
pub extern "api.inc" fn api_inc(x: int) -> int
pub extern "api.unused" fn api_unused(x: int) -> int
"#,
        )
        .map_err(|e| e.to_string())?;

        let main_source = r#"
import host_api

let global_inc = api_inc

fn apply_twice<T>(f: fn(T) -> T, x: T) -> T {
    return f(f(x))
}

fn main() {
    assert(api_inc(9) == 10)
    assert(global_inc(41) == 42)
    assert(apply_twice(api_inc, 5) == 7)
}
"#;
        std::fs::write(&main_path, main_source).map_err(|e| e.to_string())?;

        // Notice `api.unused` is imported via wildcard but never called, so only
        // `api.inc` needs to be registered.
        let status = jit_run_in_process_with_host_symbols(
            main_path.to_str().expect("utf-8 path"),
            main_source,
            &[("api.inc", host_inc as *const u8)],
        )?;
        assert_eq!(status, 0);
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result.expect("imported extern fn with globals and generics should succeed");
}

#[test]
fn extern_fn_rejects_unsupported_types_and_symbol_collisions() {
    let unsupported_cases = [
        ("extern fn bad_chan(x: Channel<int>)", "Channel<int>"),
        ("extern fn bad_arr(xs: [int]) -> int", "bad_arr"),
        (
            "struct Point { x: int }\nextern fn bad_struct(p: Point) -> int",
            "Point",
        ),
        ("extern fn bad_ret() -> Channel<int>", "Channel<int>"),
        ("extern fn bad_opt(x: int) -> int?", "bad_opt"),
        ("extern fn bad_fn(cb: fn(int) -> int)", "bad_fn"),
        ("extern fn bad_any(x: any) -> int", "any"),
        ("extern fn bad_void_param(x: void)", "void"),
        (
            "extern \"a.b\" fn first(x: int) -> int\nextern \"a-b\" fn second(x: int) -> int",
            "collides",
        ),
        (
            "extern \"a.b\" fn first(x: int) -> int\nextern \"a.b\" fn second(x: float) -> float",
            "different C-ABI signature",
        ),
        (
            "extern \"lira_rt_alloc\" fn hijack(n: int, k: int) -> int",
            "reserved",
        ),
    ];

    for (source, expected_needle) in unsupported_cases {
        let analysis = lirac::analyze_with_imports("unsupported.li", source)
            .unwrap_or_else(|e| panic!("expected source to analyze:\n{source}\nerr: {e:?}"));
        assert!(
            analysis.diagnostics.is_empty(),
            "unexpected checker diagnostics for:\n{source}\n{:?}",
            analysis.diagnostics
        );
        let err = lira_codegen::jit::run(&analysis.program, &analysis.sema)
            .expect_err(&format!("expected Unsupported error for:\n{source}"));
        assert!(
            matches!(err, CodegenError::Unsupported { .. }),
            "expected CodegenError::Unsupported for:\n{source}\ngot: {err:?}"
        );
        let rendered = err.to_string();
        assert!(
            rendered.contains(expected_needle),
            "expected `{expected_needle}` in error for:\n{source}\ngot: {rendered}"
        );
    }
}

#[test]
fn aot_extern_fn_links_c_object_and_executes_standalone_binary() {
    let dir = scratch_dir("aot");
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let result = (|| -> Result<(), String> {
        let c_source = r#"
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>

typedef struct LiraHeader {
    uint32_t kind;
    uint32_t flags;
    int64_t rc;
} LiraHeader;

typedef struct LiraStr {
    LiraHeader hdr;
    int64_t len;
    char data[1];
} LiraStr;

extern LiraStr *lira_rt_str_new(const char *bytes, int64_t len);

int64_t lira_host_c_math_mul_add(int64_t a, int64_t b, int64_t c) {
    return a * b + c;
}

double c_blend(double a, double b, int8_t use_second) {
    return use_second ? b : a;
}

int8_t lira_host_c_flag_gt10(int64_t x) {
    return x > 10 ? 7 : 0;
}

LiraStr *lira_host_c_str_wrap(const LiraStr *s) {
    if (s == NULL) {
        return lira_rt_str_new("<>", 2);
    }
    int64_t n = s->len;
    char *buf = (char *)malloc((size_t)n + 2);
    buf[0] = '[';
    if (n > 0) {
        memcpy(buf + 1, s->data, (size_t)n);
    }
    buf[n + 1] = ']';
    LiraStr *out = lira_rt_str_new(buf, n + 2);
    free(buf);
    return out;
}
"#;

        let c_path = dir.join("host.c");
        let obj_path = dir.join("host.o");
        let bin_path = dir.join("app");
        std::fs::write(&c_path, c_source).map_err(|e| e.to_string())?;

        let cc = c_compiler();
        let cc_output = Command::new(&cc)
            .arg("-c")
            .arg(&c_path)
            .arg("-o")
            .arg(&obj_path)
            .output()
            .map_err(|e| format!("failed to run `{cc}`: {e}"))?;
        if !cc_output.status.success() {
            return Err(format!(
                "`{cc} -c` failed:\n{}",
                String::from_utf8_lossy(&cc_output.stderr)
            ));
        }

        assert_eq!(
            extern_c_symbol_name("c_math.mul_add"),
            "lira_host_c_math_mul_add"
        );
        assert_eq!(extern_c_symbol_name("c_blend"), "c_blend");

        let lira_source = r#"
extern "c_math.mul_add" fn mul_add(a: int, b: int, c: int = 5) -> int
extern fn c_blend(a: float, b: float, use_second: bool) -> float
extern "c_flag.gt10" fn gt10(x: int) -> bool
extern "c_str.wrap" fn wrap(s: string) -> string

fn main() {
    println(mul_add(6, 7, 1))
    println(mul_add(c: 10, a: 3, b: 4))
    println(mul_add(2, 8))

    let f = mul_add
    println(f(3, 5, 2))

    println(c_blend(1.5, 4.25, false))
    println(c_blend(1.5, 4.25, true))

    println(gt10(15) == true)
    println((gt10(15) as int))
    println(gt10(3) == false)

    let joined = "li" + "ra"
    println(wrap(joined))
}
"#;

        let li_path = dir.join("program.li");
        std::fs::write(&li_path, lira_source).map_err(|e| e.to_string())?;
        let li_str = li_path.to_str().expect("utf-8 path");

        // Negative: linking without the host object must fail cleanly.
        let unlinked_bin = dir.join("unlinked_app");
        let missing_link = build_native(li_str, lira_source, &unlinked_bin)
            .expect_err("linking without host.o must fail");
        assert!(
            missing_link.contains("linking failed"),
            "expected linker error, got: {missing_link}"
        );

        // Positive: link with host.o and run the resulting standalone binary.
        build_native_with_link_inputs(li_str, lira_source, &bin_path, &[obj_path.as_path()])?;

        let run_output = Command::new(&bin_path)
            .output()
            .map_err(|e| format!("failed to run {}: {e}", bin_path.display()))?;
        if !run_output.status.success() {
            return Err(format!(
                "AOT binary failed ({}):\nstdout: {}\nstderr: {}",
                run_output.status,
                String::from_utf8_lossy(&run_output.stdout),
                String::from_utf8_lossy(&run_output.stderr)
            ));
        }

        let stdout = String::from_utf8_lossy(&run_output.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(
            lines,
            vec!["43", "22", "21", "17", "1.5", "4.25", "true", "1", "true", "[lira]"],
            "unexpected AOT stdout:\n{stdout}"
        );
        Ok(())
    })();

    let _ = std::fs::remove_dir_all(&dir);
    result.expect("AOT extern fn test failed");
}

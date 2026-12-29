//! VM Syscall Dispatch

use super::VM;
use crate::heap::{Gc, GcCell};
#[cfg(feature = "std")]
use crate::runtime::Runtime;
use crate::value::{TupleData, Value};
#[cfg(feature = "std")]
use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

impl VM {
    pub(super) fn handle_syscall(&mut self, num: u8) -> Result<(), String> {
        // The vast majority of syscalls follow one uniform shape: pop N typed
        // arguments (in reverse-of-push order), call a single `self.runtime`
        // method, then push the wrapped result. The `syscall!` macro below
        // generates those arms so they stay byte-for-byte equivalent to the
        // hand-written form: all arguments are popped first, then matched as one
        // tuple against the expected types (preserving the same pop order and the
        // same single "requires ... arguments" error on a type mismatch).
        //
        // Irregular arms (sys_exit, print/println, env_get's Option->Null,
        // json passthrough, HTTP response tuples, and the few syscalls with
        // bespoke error/Option handling) are left explicit and individually
        // commented further down.
        //
        // Result specifiers wrap the runtime method's return into a Value:
        //   Str      String      -> Value::String
        //   Int      i64         -> Value::Int
        //   Bool     bool        -> Value::Bool
        //   Float    f64         -> Value::Float
        //   StrArray Vec<String> -> Value::Array of Value::String
        //   IntArray Vec<i64>    -> Value::Array of Value::Int
        macro_rules! sys_wrap {
            (Str, $e:expr) => {
                Value::String(Rc::new($e))
            };
            (Int, $e:expr) => {
                Value::Int($e)
            };
            (Bool, $e:expr) => {
                Value::Bool($e)
            };
            (Float, $e:expr) => {
                Value::Float($e)
            };
            (StrArray, $e:expr) => {
                Value::Array(Gc::new(GcCell::new(
                    $e.into_iter()
                        .map(|s| Value::String(Rc::new(s)))
                        .collect::<Vec<_>>(),
                )))
            };
            (IntArray, $e:expr) => {
                Value::Array(Gc::new(GcCell::new(
                    $e.into_iter().map(Value::Int).collect::<Vec<_>>(),
                )))
            };
        }
        // `sys_typed!` covers the str/int-argument arms: it pops every argument
        // first (in last-pushed-first order), then matches them all as a single
        // tuple so a type mismatch yields one combined error and never leaves a
        // partially-drained stack -- identical to the original hand-written form.
        //
        //   sys_pat!  -> the per-arg match pattern (binds the inner value)
        //   sys_call! -> how the bound value is passed to the runtime method
        //   sys_desc! -> the type word used in the mismatch error message
        macro_rules! sys_pat {
            (str, $b:ident) => {
                Value::String($b)
            };
            (int, $b:ident) => {
                Value::Int($b)
            };
        }
        // Bindings come from a by-reference match (see `sys_typed!`), so `str`
        // binds `&IString` and `int` binds `&i64`. Deref to the shapes the
        // runtime methods expect (`&str` and `i64`).
        macro_rules! sys_call {
            (str, $b:ident) => {
                &**$b
            };
            (int, $b:ident) => {
                *$b
            };
        }
        macro_rules! sys_desc {
            (str) => {
                "string"
            };
            (int) => {
                "int"
            };
        }
        macro_rules! sys_typed {
            // Single argument: error reads "NAME requires <type> argument".
            ($name:literal, $a:ident $b:ident => $ret:ident : $method:ident) => {{
                let $b = self.pop()?;
                // Match by reference; `sys_call!` derefs the resulting reference
                // bindings back to the method's arg types.
                match &$b {
                    sys_pat!($a, $b) => {
                        let result = self.runtime.$method(sys_call!($a, $b));
                        self.stack.push(sys_wrap!($ret, result));
                        Ok(())
                    }
                    _ => Err(concat!($name, " requires ", sys_desc!($a), " argument").to_string()),
                }
            }};
            // Multiple arguments: error reads "NAME requires (t1, t2, ...) arguments".
            ($name:literal, $($a:ident $b:ident),+ => $ret:ident : $method:ident) => {{
                // Reverse-pop so the right-most (last-pushed) arg is popped first.
                sys_typed!(@pop_rev self, $($a $b),+);
                match ( $( &$b ),+ , ) {
                    ( $( sys_pat!($a, $b) ),+ , ) => {
                        let result = self.runtime.$method( $( sys_call!($a, $b) ),+ );
                        self.stack.push(sys_wrap!($ret, result));
                        Ok(())
                    }
                    _ => Err(concat!(
                        $name, " requires (",
                        sys_typed!(@desc_list $($a),+),
                        ") arguments"
                    ).to_string()),
                }
            }};
            // Pop the argument list right-to-left, recursing on the tail first so
            // the last-declared (last-pushed) binding is popped before the rest.
            (@pop_rev $s:ident, $a0:ident $b0:ident) => {
                let $b0 = $s.pop()?;
            };
            (@pop_rev $s:ident, $a0:ident $b0:ident, $($a:ident $b:ident),+) => {
                sys_typed!(@pop_rev $s, $($a $b),+);
                let $b0 = $s.pop()?;
            };
            // Comma-joined type words, evaluated at compile time via concat!.
            (@desc_list $a:ident) => { sys_desc!($a) };
            (@desc_list $a0:ident, $($a:ident),+) => {
                concat!(sys_desc!($a0), ", ", sys_typed!(@desc_list $($a),+))
            };
        }
        // `sys_noarg!` covers the zero-argument arms: call the runtime method and
        // push the wrapped result.
        macro_rules! sys_noarg {
            ($ret:ident : $method:ident) => {{
                let result = self.runtime.$method();
                self.stack.push(sys_wrap!($ret, result));
                Ok(())
            }};
        }
        // `sys_math1!` / `sys_math2!` cover the float-math arms: pop the
        // argument(s), coerce Int|Float -> f64 (erroring otherwise with the
        // original "requires numeric argument(s)" message), call, push the result.
        macro_rules! sys_math1 {
            ($name:literal => $ret:ident : $method:ident) => {{
                let x = self.pop()?;
                let x = match x {
                    Value::Float(f) => f,
                    Value::Int(i) => i as f64,
                    _ => return Err(concat!($name, " requires numeric argument").to_string()),
                };
                let result = self.runtime.$method(x);
                self.stack.push(sys_wrap!($ret, result));
                Ok(())
            }};
        }
        macro_rules! sys_math2 {
            ($name:literal => $ret:ident : $method:ident) => {{
                let b = self.pop()?;
                let a = self.pop()?;
                let a = match a {
                    Value::Float(f) => f,
                    Value::Int(i) => i as f64,
                    _ => return Err(concat!($name, " requires numeric arguments").to_string()),
                };
                let b = match b {
                    Value::Float(f) => f,
                    Value::Int(i) => i as f64,
                    _ => return Err(concat!($name, " requires numeric arguments").to_string()),
                };
                let result = self.runtime.$method(a, b);
                self.stack.push(sys_wrap!($ret, result));
                Ok(())
            }};
        }
        let sandbox = self.runtime.sandbox_policy();
        match num {
            10..=16 | 90..=101 if !sandbox.allow_fs => {
                return Err("sandbox: filesystem access is disabled".to_string());
            }
            80..=84 | 120..=122 if !sandbox.allow_net => {
                return Err("sandbox: network access is disabled".to_string());
            }
            21 | 202 | 203 | 205..=207 if !sandbox.allow_env => {
                return Err("sandbox: environment access is disabled".to_string());
            }
            _ => {}
        }

        match num {
            // sys_exit
            0 => {
                let code = self.pop()?;
                self.main_exit_code = match code {
                    Value::Int(n) => n as i32,
                    _ => 1,
                };
                self.exit_requested = true;
                Ok(())
            }
            // sys_print
            1 => {
                let value = self.pop()?;
                self.runtime.print(&value);
                Ok(())
            }
            // sys_println
            2 => {
                let value = self.pop()?;
                self.runtime.println(&value);
                Ok(())
            }
            // sys_read_line
            3 => {
                let line = self.runtime.read_line()?;
                self.stack.push(Value::String(Rc::new(line)));
                Ok(())
            }
            // sys_time_ms
            4 => sys_noarg!(Int: current_time_millis),
            // sys_sleep_ms
            5 => {
                let millis = self.pop()?;
                let Value::Int(ms) = millis else {
                    return Err("sleep requires integer milliseconds".to_string());
                };
                // In fiber mode with the default host platform, offload the
                // sleep so the fiber parks and other fibers run.
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                        Runtime::sleep_blocking(ms);
                        Ok(crate::io_pool::IoValue::Unit)
                    }));
                    return Ok(());
                }
                self.runtime.sleep(ms);
                // Push Null so the inline path matches the offload path (which
                // yields Unit -> Null); the statement's trailing Pop consumes it.
                self.stack.push(Value::Null);
                Ok(())
            }
            // time_secs() -> int
            6 => sys_noarg!(Int: current_time_secs),
            // time_micros() -> int
            7 => sys_noarg!(Int: current_time_micros),
            // time_nanos() -> int
            8 => sys_noarg!(Int: current_time_nanos),

            // ================================================================
            // File I/O syscalls (10-19)
            // ================================================================

            // file_open(path: string, mode: int) -> int
            10 => {
                let mode = self.pop()?;
                let path = self.pop()?;
                let (Value::String(path), Value::Int(mode)) = (&path, &mode) else {
                    return Err("file_open requires (string, int) arguments".to_string());
                };
                let mode = *mode;
                // The (blocking) open runs on the pool; deliver_io allocates the
                // fd and inserts on success, so a failed open consumes no id.
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    let abs_path = self.absolutize(path);
                    self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                        match Runtime::open_file_blocking(&abs_path, mode) {
                            Ok(file) => Ok(crate::io_pool::IoValue::FileOpened(file)),
                            Err(_) => Ok(crate::io_pool::IoValue::Int(-1)),
                        }
                    }));
                    return Ok(());
                }
                match self.runtime.file_open(path, mode) {
                    Ok(fd) => self.stack.push(Value::Int(fd)),
                    Err(_e) => {
                        self.stack.push(Value::Int(-1));
                        #[cfg(feature = "std")]
                        eprintln!("file_open error: {}", _e);
                    }
                }
                Ok(())
            }
            // file_read(fd: int, max_bytes: int) -> string
            11 => {
                let max_bytes = self.pop()?;
                let fd = self.pop()?;
                let (Value::Int(fd), Value::Int(max_bytes)) = (&fd, &max_bytes) else {
                    return Err("file_read requires (int, int) arguments".to_string());
                };
                let (fd, max_bytes) = (*fd, *max_bytes);
                // Check the file out of the registry and read on the pool. If it
                // is missing or already in flight, fail with the "" contract.
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    if let Some(mut file) = self.runtime.checkout_file(fd) {
                        self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                            // On a read error still return the handle (so it isn't
                            // dropped/closed) with the empty-string error contract.
                            let data = Runtime::read_file_blocking(&mut file, max_bytes)
                                .unwrap_or_default();
                            Ok(crate::io_pool::IoValue::FileOp {
                                fd,
                                file,
                                result: Box::new(crate::io_pool::IoValue::Str(data)),
                            })
                        }));
                        return Ok(());
                    }
                    self.stack.push(Value::String(Rc::new(String::new())));
                    return Ok(());
                }
                match self.runtime.file_read(fd, max_bytes) {
                    Ok(data) => self.stack.push(Value::String(Rc::new(data))),
                    Err(_e) => {
                        self.stack.push(Value::String(Rc::new(String::new())));
                        #[cfg(feature = "std")]
                        eprintln!("file_read error: {}", _e);
                    }
                }
                Ok(())
            }
            // file_write(fd: int, data: string) -> int
            12 => {
                let data = self.pop()?;
                let fd = self.pop()?;
                let (Value::Int(fd), Value::String(data)) = (&fd, &data) else {
                    return Err("file_write requires (int, string) arguments".to_string());
                };
                let (fd, data) = (*fd, (**data).clone());
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    if let Some(mut file) = self.runtime.checkout_file(fd) {
                        self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                            let bytes =
                                Runtime::write_file_blocking(&mut file, &data).unwrap_or(-1);
                            Ok(crate::io_pool::IoValue::FileOp {
                                fd,
                                file,
                                result: Box::new(crate::io_pool::IoValue::Int(bytes)),
                            })
                        }));
                        return Ok(());
                    }
                    self.stack.push(Value::Int(-1));
                    return Ok(());
                }
                match self.runtime.file_write(fd, &data) {
                    Ok(bytes) => self.stack.push(Value::Int(bytes)),
                    Err(_e) => {
                        self.stack.push(Value::Int(-1));
                        #[cfg(feature = "std")]
                        eprintln!("file_write error: {}", _e);
                    }
                }
                Ok(())
            }
            // file_close(fd: int) -> bool
            13 => {
                let fd = self.pop()?;
                match &fd {
                    Value::Int(fd) => {
                        let success = self.runtime.file_close(*fd).is_ok();
                        self.stack.push(Value::Bool(success));
                        Ok(())
                    }
                    _ => Err("file_close requires int argument".to_string()),
                }
            }
            // file_exists(path: string) -> bool
            14 => sys_typed!("file_exists", str path => Bool: file_exists),
            // file_size(path: string) -> int
            15 => {
                let path = self.pop()?;
                match &path {
                    Value::String(path) => {
                        let size = self.runtime.file_size(path).unwrap_or(-1);
                        self.stack.push(Value::Int(size));
                        Ok(())
                    }
                    _ => Err("file_size requires string argument".to_string()),
                }
            }
            // file_seek(fd: int, offset: int, whence: int) -> int
            16 => {
                let whence = self.pop()?;
                let offset = self.pop()?;
                let fd = self.pop()?;
                let (Value::Int(fd), Value::Int(offset), Value::Int(whence)) =
                    (&fd, &offset, &whence)
                else {
                    return Err("file_seek requires (int, int, int) arguments".to_string());
                };
                let pos = self.runtime.file_seek(*fd, *offset, *whence).unwrap_or(-1);
                self.stack.push(Value::Int(pos));
                Ok(())
            }

            // ================================================================
            // Environment syscalls (20-29)
            // ================================================================

            // env_get(name: string) -> string (or null)
            20 => {
                let name = self.pop()?;
                match &name {
                    Value::String(name) => {
                        if !sandbox.allow_env && !self.runtime.has_env_override(name) {
                            return Err("sandbox: environment access is disabled".to_string());
                        }
                        let value = self.runtime.env_get(name);
                        self.stack.push(match value {
                            Some(v) => Value::String(Rc::new(v)),
                            None => Value::Null,
                        });
                        Ok(())
                    }
                    _ => Err("env_get requires string argument".to_string()),
                }
            }
            // env_args() -> array of strings
            21 => sys_noarg!(StrArray: env_args),

            // ================================================================
            // Extended environment syscalls (200-207)
            // ================================================================

            // env_set(name: string, value: string) -> bool
            200 => sys_typed!("env_set", str name, str value => Bool: env_set),
            // env_remove(name: string) -> bool
            201 => sys_typed!("env_remove", str name => Bool: env_remove),
            // env_all() -> [string] (key=value pairs)
            202 => sys_noarg!(StrArray: env_all),
            // env_keys() -> [string]
            203 => sys_noarg!(StrArray: env_keys),
            // env_has(name: string) -> bool
            204 => {
                let name = self.pop()?;
                match &name {
                    Value::String(name) => {
                        if !sandbox.allow_env && !self.runtime.has_env_override(name) {
                            return Err("sandbox: environment access is disabled".to_string());
                        }
                        let present = self.runtime.env_has(name);
                        self.stack.push(Value::Bool(present));
                        Ok(())
                    }
                    _ => Err("env_has requires string argument".to_string()),
                }
            }
            // env_exe() -> string
            205 => sys_noarg!(Str: env_exe),
            // env_temp_dir() -> string
            206 => sys_noarg!(Str: env_temp_dir),
            // env_home_dir() -> string
            207 => sys_noarg!(Str: env_home_dir),

            // ================================================================
            // String operation syscalls (30-39)
            // ================================================================

            // str_char_code(str: string, index: int) -> int
            30 => sys_typed!("str_char_code", str s, int index => Int: str_char_code),
            // str_from_char_code(code: int) -> string
            31 => sys_typed!("str_from_char_code", int code => Str: str_from_char_code),
            // str_to_upper(str: string) -> string
            32 => sys_typed!("str_to_upper", str s => Str: str_to_upper),
            // str_to_lower(str: string) -> string
            33 => sys_typed!("str_to_lower", str s => Str: str_to_lower),
            // str_substring(str: string, start: int, end: int) -> string
            34 => sys_typed!("str_substring", str s, int start, int end => Str: str_substring),
            // str_index_of(str: string, substr: string) -> int
            35 => sys_typed!("str_index_of", str s, str substr => Int: str_index_of),
            // str_split(str: string, delimiter: string) -> [string]
            36 => sys_typed!("str_split", str s, str delimiter => StrArray: str_split),
            // str_trim(str: string) -> string
            37 => sys_typed!("str_trim", str s => Str: str_trim),
            // str_trim_start(str: string) -> string
            38 => sys_typed!("str_trim_start", str s => Str: str_trim_start),
            // str_trim_end(str: string) -> string
            39 => sys_typed!("str_trim_end", str s => Str: str_trim_end),

            // ================================================================
            // Random number generation syscalls (40-41)
            // ================================================================

            // random_float() -> float (0.0 to 1.0)
            40 => sys_noarg!(Float: random_float),
            // random_int(min: int, max: int) -> int
            41 => sys_typed!("random_int", int min, int max => Int: random_int),

            // ================================================================
            // Base64 encoding/decoding syscalls (60-63)
            // ================================================================

            // base64_encode(input: string) -> string
            60 => sys_typed!("base64_encode", str s => Str: base64_encode),
            // base64_decode(input: string) -> string
            61 => {
                let input = self.pop()?;
                match &input {
                    Value::String(s) => {
                        match self.runtime.base64_decode(s) {
                            Ok(decoded) => {
                                self.stack.push(Value::String(Rc::new(decoded)));
                                Ok(())
                            }
                            Err(_e) => {
                                // Push empty string on decode error
                                self.stack.push(Value::String(Rc::new(String::new())));
                                #[cfg(feature = "std")]
                                eprintln!("base64_decode error: {}", _e);
                                Ok(())
                            }
                        }
                    }
                    _ => Err("base64_decode requires string argument".to_string()),
                }
            }
            // base64_encode_url(input: string) -> string
            62 => sys_typed!("base64_encode_url", str s => Str: base64_encode_url),
            // base64_decode_url(input: string) -> string
            63 => {
                let input = self.pop()?;
                match &input {
                    Value::String(s) => {
                        match self.runtime.base64_decode_url(s) {
                            Ok(decoded) => {
                                self.stack.push(Value::String(Rc::new(decoded)));
                                Ok(())
                            }
                            Err(_e) => {
                                // Push empty string on decode error
                                self.stack.push(Value::String(Rc::new(String::new())));
                                #[cfg(feature = "std")]
                                eprintln!("base64_decode_url error: {}", _e);
                                Ok(())
                            }
                        }
                    }
                    _ => Err("base64_decode_url requires string argument".to_string()),
                }
            }

            // ================================================================
            // Cryptographic hash syscalls (70-73)
            // ================================================================

            // md5(input: string) -> string (hex)
            70 => sys_typed!("md5", str s => Str: hash_md5),
            // sha1(input: string) -> string (hex)
            71 => sys_typed!("sha1", str s => Str: hash_sha1),
            // sha256(input: string) -> string (hex)
            72 => sys_typed!("sha256", str s => Str: hash_sha256),
            // sha512(input: string) -> string (hex)
            73 => sys_typed!("sha512", str s => Str: hash_sha512),

            // ================================================================
            // JSON syscalls (50-52)
            // ================================================================

            // json_parse(json_str: string) -> value
            50 => {
                let input = self.pop()?;
                match &input {
                    Value::String(s) => match self.runtime.json_parse(s) {
                        Ok(value) => {
                            self.stack.push(value);
                            Ok(())
                        }
                        Err(_e) => {
                            // Push null on parse error
                            self.stack.push(Value::Null);
                            #[cfg(feature = "std")]
                            eprintln!("json_parse error: {}", _e);
                            Ok(())
                        }
                    },
                    _ => Err("json_parse requires string argument".to_string()),
                }
            }
            // json_stringify(value) -> string
            51 => {
                let value = self.pop()?;
                let json_str = self.runtime.json_stringify(&value);
                self.stack.push(Value::String(Rc::new(json_str)));
                Ok(())
            }
            // json_stringify_pretty(value) -> string
            52 => {
                let value = self.pop()?;
                let json_str = self.runtime.json_stringify_pretty(&value);
                self.stack.push(Value::String(Rc::new(json_str)));
                Ok(())
            }

            // ================================================================
            // TCP Networking syscalls (80-84)
            // ================================================================

            // tcp_connect(host: string, port: int) -> int (socket id or -1)
            80 => {
                let port = self.pop()?;
                let host = self.pop()?;
                let (Value::String(host), Value::Int(port)) = (&host, &port) else {
                    return Err("tcp_connect requires (string, int) arguments".to_string());
                };
                let (host, port) = ((**host).clone(), *port);
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                        match Runtime::tcp_connect_blocking(&host, port) {
                            Some(stream) => Ok(crate::io_pool::IoValue::TcpConnected(stream)),
                            None => Ok(crate::io_pool::IoValue::Int(-1)),
                        }
                    }));
                    return Ok(());
                }
                let id = self.runtime.tcp_connect(&host, port);
                self.stack.push(Value::Int(id));
                Ok(())
            }
            // tcp_write(socket_id: int, data: string) -> int (bytes written or -1)
            81 => {
                let data = self.pop()?;
                let socket_id = self.pop()?;
                let (Value::Int(socket_id), Value::String(data)) = (&socket_id, &data) else {
                    return Err("tcp_write requires (int, string) arguments".to_string());
                };
                let (socket_id, data) = (*socket_id, (**data).clone());
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    if let Some(mut stream) = self.runtime.checkout_socket(socket_id) {
                        self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                            let n = Runtime::tcp_write_blocking(&mut stream, &data);
                            Ok(crate::io_pool::IoValue::TcpOp {
                                id: socket_id,
                                stream,
                                result: Box::new(crate::io_pool::IoValue::Int(n)),
                            })
                        }));
                        return Ok(());
                    }
                    self.stack.push(Value::Int(-1));
                    return Ok(());
                }
                let n = self.runtime.tcp_write(socket_id, &data);
                self.stack.push(Value::Int(n));
                Ok(())
            }
            // tcp_read(socket_id: int, max_bytes: int) -> string
            82 => {
                let max_bytes = self.pop()?;
                let socket_id = self.pop()?;
                let (Value::Int(socket_id), Value::Int(max_bytes)) = (&socket_id, &max_bytes)
                else {
                    return Err("tcp_read requires (int, int) arguments".to_string());
                };
                let (socket_id, max_bytes) = (*socket_id, *max_bytes);
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    if let Some(mut stream) = self.runtime.checkout_socket(socket_id) {
                        self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                            let s = Runtime::tcp_read_blocking(&mut stream, max_bytes);
                            Ok(crate::io_pool::IoValue::TcpOp {
                                id: socket_id,
                                stream,
                                result: Box::new(crate::io_pool::IoValue::Str(s)),
                            })
                        }));
                        return Ok(());
                    }
                    self.stack.push(Value::String(Rc::new(String::new())));
                    return Ok(());
                }
                let s = self.runtime.tcp_read(socket_id, max_bytes);
                self.stack.push(Value::String(Rc::new(s)));
                Ok(())
            }
            // tcp_close(socket_id: int) -> bool  (inline: fast, drops the socket)
            83 => sys_typed!("tcp_close", int socket_id => Bool: tcp_close),
            // dns_lookup(hostname: string) -> string (IP address or empty)
            84 => {
                let hostname = self.pop()?;
                let Value::String(hostname) = &hostname else {
                    return Err("dns_lookup requires string argument".to_string());
                };
                let hostname = (**hostname).clone();
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                        Ok(crate::io_pool::IoValue::Str(Runtime::dns_lookup_blocking(
                            &hostname,
                        )))
                    }));
                    return Ok(());
                }
                let s = self.runtime.dns_lookup(&hostname);
                self.stack.push(Value::String(Rc::new(s)));
                Ok(())
            }

            // ================================================================
            // OS syscalls (90-101)
            // ================================================================

            // getcwd() -> string
            90 => sys_noarg!(Str: os_getcwd),
            // chdir(path: string) -> bool
            91 => sys_typed!("chdir", str path => Bool: os_chdir),
            // mkdir(path: string) -> bool
            92 => sys_typed!("mkdir", str path => Bool: os_mkdir),
            // mkdir_all(path: string) -> bool
            93 => sys_typed!("mkdir_all", str path => Bool: os_mkdir_all),
            // rmdir(path: string) -> bool
            94 => sys_typed!("rmdir", str path => Bool: os_rmdir),
            // remove(path: string) -> bool
            95 => sys_typed!("remove", str path => Bool: os_remove),
            // remove_all(path: string) -> bool  (offloaded: recursive delete)
            96 => {
                let path = self.pop()?;
                let Value::String(path) = &path else {
                    return Err("remove_all requires string argument".to_string());
                };
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    let abs_path = self.absolutize(path);
                    self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                        Ok(crate::io_pool::IoValue::Bool(
                            Runtime::os_remove_all_blocking(&abs_path),
                        ))
                    }));
                    return Ok(());
                }
                self.stack
                    .push(Value::Bool(self.runtime.os_remove_all(path)));
                Ok(())
            }
            // listdir(path: string) -> [string]  (offloaded: dir scan)
            97 => {
                let path = self.pop()?;
                let Value::String(path) = &path else {
                    return Err("listdir requires string argument".to_string());
                };
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    let abs_path = self.absolutize(path);
                    self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                        Ok(crate::io_pool::IoValue::Strs(Runtime::os_listdir_blocking(
                            &abs_path,
                        )))
                    }));
                    return Ok(());
                }
                let arr: Vec<Value> = self
                    .runtime
                    .os_listdir(path)
                    .into_iter()
                    .map(|s| Value::String(Rc::new(s)))
                    .collect();
                self.stack.push(Value::Array(Gc::new(GcCell::new(arr))));
                Ok(())
            }
            // is_dir(path: string) -> bool
            98 => sys_typed!("is_dir", str path => Bool: os_is_dir),
            // is_file(path: string) -> bool
            99 => sys_typed!("is_file", str path => Bool: os_is_file),
            // rename(from: string, to: string) -> bool
            100 => sys_typed!("rename", str from, str to => Bool: os_rename),
            // copy(from: string, to: string) -> bool
            101 => {
                let to = self.pop()?;
                let from = self.pop()?;
                let (Value::String(from), Value::String(to)) = (&from, &to) else {
                    return Err("copy requires (string, string) arguments".to_string());
                };
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    let (abs_from, abs_to) = (self.absolutize(from), self.absolutize(to));
                    self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                        Ok(crate::io_pool::IoValue::Bool(Runtime::os_copy_blocking(
                            &abs_from, &abs_to,
                        )))
                    }));
                    return Ok(());
                }
                self.stack.push(Value::Bool(self.runtime.os_copy(from, to)));
                Ok(())
            }

            // ================================================================
            // URL encoding/decoding syscalls (110-111)
            // ================================================================

            // url_encode(input: string) -> string
            110 => sys_typed!("url_encode", str s => Str: url_encode),
            // url_decode(input: string) -> string
            111 => sys_typed!("url_decode", str s => Str: url_decode),

            // ================================================================
            // HTTP Client syscalls (120-122)
            // ================================================================

            // http_get(url: string) -> (int, string) (status, body)
            120 => {
                let url = self.pop()?;
                let Value::String(url) = &url else {
                    return Err("http_get requires string argument".to_string());
                };
                let url = (**url).clone();
                // In fiber mode, offload the blocking request to the I/O pool and
                // park this fiber so other fibers run (and other requests overlap).
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                        let (status, body) = match Runtime::http_get_blocking(&url) {
                            Ok((s, _headers, b)) => (s, b),
                            Err(e) => (-1, e),
                        };
                        Ok(crate::io_pool::IoValue::HttpResponse { status, body })
                    }));
                    return Ok(());
                }
                // Sequential path: block inline.
                let (status, body) = match self.runtime.http_get(&url) {
                    Ok((status, _headers, body)) => (status, body),
                    Err(e) => (-1, e),
                };
                let tuple = vec![Value::Int(status), Value::String(Rc::new(body))];
                self.stack
                    .push(Value::Tuple(Gc::new(GcCell::new(TupleData::sealed(tuple)))));
                Ok(())
            }
            // http_post(url: string, body: string, content_type: string) -> (int, string)
            121 => {
                let content_type = self.pop()?;
                let body = self.pop()?;
                let url = self.pop()?;
                let (Value::String(url), Value::String(body), Value::String(content_type)) =
                    (&url, &body, &content_type)
                else {
                    return Err("http_post requires (string, string, string) arguments".to_string());
                };
                let (url, body, content_type) =
                    ((**url).clone(), (**body).clone(), (**content_type).clone());
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                        let (status, body) =
                            match Runtime::http_post_blocking(&url, &body, &content_type) {
                                Ok((s, _headers, b)) => (s, b),
                                Err(e) => (-1, e),
                            };
                        Ok(crate::io_pool::IoValue::HttpResponse { status, body })
                    }));
                    return Ok(());
                }
                let (status, response_body) =
                    match self.runtime.http_post(&url, &body, &content_type) {
                        Ok((status, _headers, response_body)) => (status, response_body),
                        Err(e) => (-1, e),
                    };
                let tuple = vec![Value::Int(status), Value::String(Rc::new(response_body))];
                self.stack
                    .push(Value::Tuple(Gc::new(GcCell::new(TupleData::sealed(tuple)))));
                Ok(())
            }
            // http_request(method: string, url: string, headers: string, body: string) -> (int, string)
            122 => {
                let body = self.pop()?;
                let headers = self.pop()?;
                let url = self.pop()?;
                let method = self.pop()?;
                let (
                    Value::String(method),
                    Value::String(url),
                    Value::String(headers),
                    Value::String(body),
                ) = (&method, &url, &headers, &body)
                else {
                    return Err(
                        "http_request requires (string, string, string, string) arguments"
                            .to_string(),
                    );
                };
                let (method, url, headers, body) = (
                    (**method).clone(),
                    (**url).clone(),
                    (**headers).clone(),
                    (**body).clone(),
                );
                #[cfg(feature = "std")]
                if let Some(fiber) = self.io_offload_target() {
                    self.offload_io(crate::io_pool::IoJob::new(fiber, move || {
                        let (status, body) =
                            match Runtime::http_request_blocking(&method, &url, &headers, &body) {
                                Ok((s, b)) => (s, b),
                                Err(e) => (-1, e),
                            };
                        Ok(crate::io_pool::IoValue::HttpResponse { status, body })
                    }));
                    return Ok(());
                }
                let (status, response_body) =
                    match self.runtime.http_request(&method, &url, &headers, &body) {
                        Ok((status, response_body)) => (status, response_body),
                        Err(e) => (-1, e),
                    };
                let tuple = vec![Value::Int(status), Value::String(Rc::new(response_body))];
                self.stack
                    .push(Value::Tuple(Gc::new(GcCell::new(TupleData::sealed(tuple)))));
                Ok(())
            }

            // ================================================================
            // Math syscalls (140-163)
            // ================================================================

            // sqrt(x: float) -> float
            140 => sys_math1!("sqrt" => Float: math_sqrt),
            // pow(base: float, exp: float) -> float
            141 => sys_math2!("pow" => Float: math_pow),
            // exp(x: float) -> float
            142 => sys_math1!("exp" => Float: math_exp),
            // ln(x: float) -> float
            143 => sys_math1!("ln" => Float: math_ln),
            // log10(x: float) -> float
            144 => sys_math1!("log10" => Float: math_log10),
            // log2(x: float) -> float
            145 => sys_math1!("log2" => Float: math_log2),
            // sin(x: float) -> float
            146 => sys_math1!("sin" => Float: math_sin),
            // cos(x: float) -> float
            147 => sys_math1!("cos" => Float: math_cos),
            // tan(x: float) -> float
            148 => sys_math1!("tan" => Float: math_tan),
            // asin(x: float) -> float
            149 => sys_math1!("asin" => Float: math_asin),
            // acos(x: float) -> float
            150 => sys_math1!("acos" => Float: math_acos),
            // atan(x: float) -> float
            151 => sys_math1!("atan" => Float: math_atan),
            // atan2(y: float, x: float) -> float
            152 => sys_math2!("atan2" => Float: math_atan2),
            // sinh(x: float) -> float
            153 => sys_math1!("sinh" => Float: math_sinh),
            // cosh(x: float) -> float
            154 => sys_math1!("cosh" => Float: math_cosh),
            // tanh(x: float) -> float
            155 => sys_math1!("tanh" => Float: math_tanh),
            // floor(x: float) -> float
            156 => sys_math1!("floor" => Float: math_floor),
            // ceil(x: float) -> float
            157 => sys_math1!("ceil" => Float: math_ceil),
            // round(x: float) -> float
            158 => sys_math1!("round" => Float: math_round),
            // trunc(x: float) -> float
            159 => sys_math1!("trunc" => Float: math_trunc),
            // is_nan(x: float) -> bool
            160 => sys_math1!("is_nan" => Bool: math_is_nan),
            // is_infinite(x: float) -> bool
            161 => sys_math1!("is_infinite" => Bool: math_is_infinite),
            // is_finite(x: float) -> bool
            162 => sys_math1!("is_finite" => Bool: math_is_finite),
            // abs(x: float) -> float
            163 => sys_math1!("abs" => Float: math_abs_float),

            // ================================================================
            // Extended Time syscalls (130-135)
            // ================================================================

            // time_format_iso(timestamp_ms: int) -> string
            130 => sys_typed!("time_format_iso", int ms => Str: time_format_iso),
            // time_format(timestamp_ms: int, format: string) -> string
            131 => sys_typed!("time_format", int ms, str fmt => Str: time_format),
            // time_parse_iso(string) -> int
            132 => sys_typed!("time_parse_iso", str s => Int: time_parse_iso),
            // time_timezone_offset() -> int
            133 => sys_noarg!(Int: time_timezone_offset),
            // time_components(timestamp_ms: int) -> [int]
            134 => sys_typed!("time_components", int ms => IntArray: time_components),
            // time_from_components(year, month, day, hour, min, sec) -> int
            135 => {
                let sec = self.pop()?;
                let min = self.pop()?;
                let hour = self.pop()?;
                let day = self.pop()?;
                let month = self.pop()?;
                let year = self.pop()?;
                match (year, month, day, hour, min, sec) {
                    (
                        Value::Int(y),
                        Value::Int(mo),
                        Value::Int(d),
                        Value::Int(h),
                        Value::Int(mi),
                        Value::Int(s),
                    ) => {
                        let result = self.runtime.time_from_components(y, mo, d, h, mi, s);
                        self.stack.push(Value::Int(result));
                        Ok(())
                    }
                    _ => Err("time_from_components requires 6 int arguments".to_string()),
                }
            }

            // ================================================================
            // Regex syscalls (170-177)
            // ================================================================

            // regex_match(pattern: string, text: string) -> bool
            #[cfg(feature = "std")]
            170 => sys_typed!("regex_match", str pattern, str text => Bool: regex_match),
            // regex_find(pattern: string, text: string) -> string
            #[cfg(feature = "std")]
            171 => sys_typed!("regex_find", str pattern, str text => Str: regex_find),
            // regex_find_all(pattern: string, text: string) -> [string]
            #[cfg(feature = "std")]
            172 => sys_typed!("regex_find_all", str pattern, str text => StrArray: regex_find_all),
            // regex_replace(pattern: string, text: string, replacement: string) -> string
            #[cfg(feature = "std")]
            173 => {
                sys_typed!("regex_replace", str pattern, str text, str replacement => Str: regex_replace)
            }
            // regex_replace_all(pattern: string, text: string, replacement: string) -> string
            #[cfg(feature = "std")]
            174 => {
                sys_typed!("regex_replace_all", str pattern, str text, str replacement => Str: regex_replace_all)
            }
            // regex_split(pattern: string, text: string) -> [string]
            #[cfg(feature = "std")]
            175 => sys_typed!("regex_split", str pattern, str text => StrArray: regex_split),
            // regex_captures(pattern: string, text: string) -> [string]
            #[cfg(feature = "std")]
            176 => sys_typed!("regex_captures", str pattern, str text => StrArray: regex_captures),
            // regex_is_valid(pattern: string) -> bool
            #[cfg(feature = "std")]
            177 => sys_typed!("regex_is_valid", str pattern => Bool: regex_is_valid),
            #[cfg(not(feature = "std"))]
            170..=177 => Err("regex syscalls require the 'std' feature".to_string()),

            // ================================================================
            // UUID syscalls (190-193)
            // ================================================================

            // uuid_v4() -> string
            190 => sys_noarg!(Str: uuid_v4),
            // uuid_v7() -> string
            191 => sys_noarg!(Str: uuid_v7),
            // uuid_is_valid(s: string) -> bool
            192 => sys_typed!("uuid_is_valid", str s => Bool: uuid_is_valid),
            // uuid_nil() -> string
            193 => sys_noarg!(Str: uuid_nil),

            _ => Err(format!("Unknown syscall: {}", num)),
        }
    }
}

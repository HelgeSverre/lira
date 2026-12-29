//! Synchronous Host Callback Invocation
//!
//! Enables embedders (GUI event loops, web/WASM hosts, plugin hosts) to run a
//! module's top-level initialization via [`VM::run`], keep the live [`VM`]
//! instance alive with its heap objects and top-level state intact, and
//! synchronously invoke Lira [`Value::Function`] or [`Value::Closure`]
//! callbacks when host events arrive.
//!
//! Host callbacks always execute synchronously on the VM thread with
//! `fiber_mode` temporarily disabled, restoring the previous `fiber_mode` on
//! return (both on success and on error). Because each invocation saves the
//! active call depth, stack length, locals length, and instruction pointer
//! dynamically, re-entrant (nested) invocations unwind only their own frames.

use super::{ErrorContext, RuntimeError, VM};
use crate::value::Value;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Saved VM execution state captured before entering a synchronous callback
/// and restored unconditionally on return or error unwind.
struct SavedCallbackState {
    ip: usize,
    call_depth: usize,
    locals_len: usize,
    stack_len: usize,
    fiber_mode: bool,
    exit_requested: bool,
    main_exit_code: i32,
    error_context: Option<ErrorContext>,
}

/// Format a [`RuntimeError`] identically to [`VM::run`]:
/// `line:col: message` (when location is known) followed by `\n  at <name>`
/// lines for each resolved call frame.
fn format_runtime_error(err: &RuntimeError) -> String {
    let mut rendered = match (err.line, err.column) {
        (Some(line), Some(col)) => format!("{line}:{col}: {}", err.message),
        _ => err.message.clone(),
    };
    for name in &err.stack {
        rendered.push_str("\n  at ");
        rendered.push_str(name);
    }
    rendered
}

impl VM {
    /// Look up a compiled top-level function by name in the program's debug
    /// symbol table.
    ///
    /// Returns `Some(Value::Function(code_offset))` when a function symbol
    /// matching `name` exists, or `None` if no such symbol is present.
    ///
    /// Note that top-level functions capturing mutable top-level bindings are
    /// represented as closures at runtime; for stateful callbacks, pass or
    /// return a [`Value::Closure`] and invoke it with [`VM::call_closure`] or
    /// [`VM::call_value`].
    pub fn lookup_function(&self, name: &str) -> Option<Value> {
        self.program
            .debug_info
            .function_symbols
            .iter()
            .find(|sym| sym.name == name)
            .map(|sym| Value::Function(sym.code_offset as usize))
    }

    /// Look up a top-level (module-scope) variable by name in the live VM.
    ///
    /// Scans `self.program.debug_info.local_symbols` in reverse for the last
    /// active module-level (`scope_depth == 0`) symbol matching `name` and
    /// returns the live [`Value`] stored at `self.locals[sym.slot]`, or `None`
    /// if no top-level symbol with `name` exists (or its slot has not been
    /// initialized yet, e.g. before [`VM::run`]).
    ///
    /// Embedders can use this after [`VM::run`] to fetch top-level values or
    /// closures (such as `let on_click = || ...`) and invoke them via
    /// [`VM::call_closure`] or [`VM::call_value`]. Inner-block, function,
    /// method, and lambda locals have `scope_depth > 0` and are never returned.
    ///
    /// Note: mutable top-level `var` bindings are boxed by `lirac` into a
    /// 1-element array cell so closures share live mutations; immutable
    /// top-level `let` bindings (including closures and heap objects) are
    /// stored directly.
    pub fn lookup_global(&self, name: &str) -> Option<Value> {
        self.program
            .debug_info
            .local_symbols
            .iter()
            .rev()
            .find(|sym| sym.scope_depth == 0 && sym.name == name)
            .and_then(|sym| self.locals.get(sym.slot as usize).cloned())
    }

    /// Synchronously invoke a Lira [`Value::Function`] or [`Value::Closure`]
    /// with `args`, returning its return [`Value`].
    ///
    /// Host callbacks execute synchronously on the VM thread with `fiber_mode`
    /// temporarily disabled (so fiber-only blocking operations such as channel
    /// send/receive or blocking `select` return a runtime error inside a
    /// callback) and restore the previous `fiber_mode` and VM execution state
    /// (`ip`, call stack, operand stack, locals, exit flag, error context) on
    /// exit.
    ///
    /// Rejects non-callable values cleanly without mutating VM state. If the
    /// callback fails at runtime (e.g. division by zero, failed `assert`, stack
    /// overflow, cancellation via `pause_flag` or `stop_check`, or an
    /// unexpected `Halt` / `exit`), only the frames pushed by this invocation
    /// are unwound so the live VM remains usable for subsequent calls and
    /// re-entrant outer frames stay intact.
    pub fn call_value(&mut self, callable: Value, args: &[Value]) -> Result<Value, String> {
        self.call_value_structured(callable, args)
            .map_err(|err| format_runtime_error(&err))
    }

    /// Validate that `closure` is a [`Value::Closure`] and invoke it
    /// synchronously with `args`.
    ///
    /// Rejects non-closure values (including bare [`Value::Function`]) with a
    /// descriptive error without mutating VM state.
    pub fn call_closure(&mut self, closure: Value, args: &[Value]) -> Result<Value, String> {
        if !matches!(closure, Value::Closure(_)) {
            return Err(format!("Expected closure, got {}", closure.type_name()));
        }
        self.call_value(closure, args)
    }

    /// Look up a compiled top-level function by `name` and invoke it
    /// synchronously with `args`.
    ///
    /// Convenience wrapper over [`VM::lookup_function`] and [`VM::call_value`].
    pub fn call_function(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        let func = self
            .lookup_function(name)
            .ok_or_else(|| format!("Function '{name}' not found"))?;
        self.call_value(func, args)
    }

    /// Structured-error counterpart to [`VM::call_value`].
    ///
    /// Behaves identically to [`VM::call_value`], but on failure returns a
    /// [`RuntimeError`] containing the bare `message`, recovered source
    /// `line`/`column` (when debug info is available), and innermost-first
    /// function-named call `stack` — matching
    /// [`crate::run_with_capture_structured`].
    ///
    /// Host callbacks execute synchronously on the VM thread with `fiber_mode`
    /// temporarily disabled; `fiber_mode` and all pre-call VM state are
    /// restored before returning on both success and error.
    pub fn call_value_structured(
        &mut self,
        callable: Value,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        if !matches!(callable, Value::Function(_) | Value::Closure(_)) {
            return Err(RuntimeError {
                message: format!("Cannot call {}", callable.type_name()),
                line: None,
                column: None,
                stack: Vec::new(),
            });
        }

        #[cfg(not(feature = "std"))]
        {
            let mut added = self.cycle_gc.track_value(&callable);
            for arg in args {
                added = added.saturating_add(self.cycle_gc.track_value(arg));
            }
            self.allocations = self.allocations.wrapping_add(added as u64);
        }

        let saved = SavedCallbackState {
            ip: self.ip,
            call_depth: self.call_stack.len(),
            locals_len: self.locals.len(),
            stack_len: self.stack.len(),
            fiber_mode: self.fiber_mode,
            exit_requested: self.exit_requested,
            main_exit_code: self.main_exit_code,
            error_context: self.error_context.take(),
        };

        // Host callbacks run synchronously on the VM thread; disable fiber
        // scheduling and clear any stale exit_requested flag for the duration
        // of the call. Both are restored unconditionally in `unwind_callback`.
        self.fiber_mode = false;
        self.exit_requested = false;

        self.stack.extend(args.iter().cloned());
        if let Err(message) = self.enter_call(&callable, args.len(), false) {
            let stack = self.call_stack_names_for(&self.call_stack);
            self.unwind_callback(saved);
            return Err(RuntimeError {
                message,
                line: None,
                column: None,
                stack,
            });
        }

        while self.call_stack.len() > saved.call_depth {
            if self.pause_flag.check_and_clear() {
                return Err(self.fail_callback(
                    saved,
                    self.ip,
                    "Execution interrupted".to_string(),
                ));
            }

            if let Some(ref check) = self.stop_check {
                if check() {
                    return Err(self.fail_callback(
                        saved,
                        self.ip,
                        "Execution stopped by user".to_string(),
                    ));
                }
            }

            if self.ip >= self.program.code.len() {
                return Err(self.fail_callback(
                    saved,
                    self.ip.saturating_sub(1),
                    "Callback reached end of bytecode without returning".to_string(),
                ));
            }

            self.maybe_collect_gc();

            let opcode_ip = self.ip;
            let opcode = match self.decode_next() {
                Ok(op) => op,
                Err(message) => return Err(self.fail_callback(saved, opcode_ip, message)),
            };

            match self.execute_opcode(opcode) {
                Ok(None) => {}
                Ok(Some(code)) => {
                    let message = if self.exit_requested {
                        format!("Callback exited with code {code} before returning")
                    } else {
                        "Callback halted unexpectedly before returning".to_string()
                    };
                    return Err(self.fail_callback(saved, opcode_ip, message));
                }
                Err(message) => {
                    return Err(self.fail_callback(saved, opcode_ip, message));
                }
            }
        }

        let return_value = if self.stack.len() > saved.stack_len {
            self.stack.pop()
        } else {
            None
        };
        let Some(return_value) = return_value else {
            let stack = self.call_stack_names_for(&self.call_stack);
            self.unwind_callback(saved);
            return Err(RuntimeError {
                message: "Callback returned without pushing a return value".to_string(),
                line: None,
                column: None,
                stack,
            });
        };

        self.unwind_callback(saved);
        Ok(return_value)
    }

    fn unwind_callback(&mut self, saved: SavedCallbackState) {
        self.call_stack.truncate(saved.call_depth);
        self.locals.truncate(saved.locals_len);
        self.stack.truncate(saved.stack_len);
        self.ip = saved.ip;
        self.fiber_mode = saved.fiber_mode;
        self.exit_requested = saved.exit_requested;
        self.main_exit_code = saved.main_exit_code;
        self.error_context = saved.error_context;
    }

    fn fail_callback(
        &mut self,
        saved: SavedCallbackState,
        error_ip: usize,
        message: String,
    ) -> RuntimeError {
        self.capture_error_context_at(error_ip);
        let context = self.error_context.take();
        let (line, column) = match context.as_ref().and_then(|ctx| ctx.location) {
            Some((line, column)) => (Some(line), Some(column)),
            None => (None, None),
        };
        let stack = context.map(|ctx| ctx.stack).unwrap_or_default();
        self.unwind_callback(saved);
        RuntimeError {
            message,
            line,
            column,
            stack,
        }
    }
}

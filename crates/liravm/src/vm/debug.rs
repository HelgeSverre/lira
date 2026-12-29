//! VM Debugging, Stepping, Snapshots, and Error Context
//!
//! Breakpoints, single-step/line/over/out/continue stepping, debug snapshots,
//! scheduler snapshots, and call-stack / error-location recovery.

use super::{CallFrame, ErrorContext, VM};
use crate::debug::{
    CallFrameInfo, DebugSnapshot, ExecutionState, LocalInfo, PauseFlag, RichValueBuilder, StepMode,
    StepOutcome, ValueInfo,
};
use crate::value::FiberId;
use crate::vm_snapshot::{
    ChannelStateSnapshot, FiberFrameSnapshot, FiberStateSnapshot, SchedulerSnapshot,
};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

impl VM {
    /// Set breakpoint line numbers (1-based)
    pub fn set_breakpoints(&mut self, lines: Vec<u32>) {
        self.breakpoints = lines.into_iter().collect();
    }

    /// Add a single breakpoint at the given line (1-based)
    pub fn add_breakpoint(&mut self, line: u32) {
        self.breakpoints.insert(line);
    }

    /// Remove a breakpoint at the given line
    pub fn remove_breakpoint(&mut self, line: u32) {
        self.breakpoints.remove(&line);
    }

    /// Clear all breakpoints
    pub fn clear_breakpoints(&mut self) {
        self.breakpoints.clear();
    }

    /// Get the current source location (line, column) from the instruction pointer
    /// Uses the debug info embedded in the bytecode
    pub fn get_current_location(&self) -> Option<(u32, u32)> {
        self.error_context
            .as_ref()
            .and_then(|context| context.location)
            .or_else(|| self.program.debug_info.lookup(self.ip as u32))
    }

    /// Build a function-named call stack for the active fiber, innermost first.
    ///
    /// Each entry is resolved through the same debug-info function-symbol table
    /// used by [`VM::get_debug_snapshot`]. The currently-executing function is
    /// listed first (the deepest `CallFrame`), followed by its callers down to
    /// `main` (which is itself a `CallFrame`, since the synthetic top-level
    /// driver at the entry point calls it). Frames whose name cannot be
    /// recovered are dropped, so the synthetic driver frame (no symbol) does not
    /// leak into the rendered stack. Returns an empty vec when there are no
    /// resolvable frames (no/empty debug info), letting callers render just the
    /// message as before.
    pub(crate) fn build_call_stack_names(&self) -> Vec<String> {
        if let Some(context) = &self.error_context {
            if !context.stack.is_empty() {
                return context.stack.clone();
            }
        }
        self.call_stack_names_for(&self.call_stack)
    }

    pub(super) fn call_stack_names_for(&self, frames: &[CallFrame]) -> Vec<String> {
        frames
            .iter()
            .rev()
            .filter_map(|frame| {
                self.program
                    .debug_info
                    .function_name_at(frame.func_offset as u32)
                    .map(|s| s.to_string())
            })
            .collect()
    }

    fn function_name_for_ip(&self, ip: usize) -> Option<String> {
        self.program
            .debug_info
            .function_symbols
            .iter()
            .filter(|symbol| symbol.code_offset as usize <= ip)
            .max_by_key(|symbol| symbol.code_offset)
            .map(|symbol| symbol.name.clone())
    }

    fn capture_error_context(&mut self, location_ip: usize, frames: &[CallFrame]) {
        self.error_context = Some(ErrorContext {
            location: self.program.debug_info.lookup(location_ip as u32),
            stack: self.call_stack_names_for(frames),
        });
    }

    pub(super) fn capture_error_context_at(&mut self, ip: usize) {
        let frames = self.call_stack.clone();
        self.capture_error_context(ip, &frames);
        if self
            .error_context
            .as_ref()
            .is_some_and(|context| context.stack.is_empty())
        {
            if let Some(name) = self.function_name_for_ip(ip) {
                if let Some(context) = self.error_context.as_mut() {
                    context.stack.push(name);
                }
            }
        }
    }

    pub(super) fn capture_fiber_failure_context(&mut self, fiber_id: FiberId) {
        let Some(fiber) = self.scheduler.get_fiber(fiber_id) else {
            self.error_context = Some(ErrorContext {
                location: None,
                stack: Vec::new(),
            });
            return;
        };

        let frames = self
            .fiber_call_stacks
            .get(&fiber_id)
            .cloned()
            .unwrap_or_default();
        // The scheduler records the operation offset before changing a parked
        // fiber to Failed. This distinguishes a direct ChanSend (whose saved
        // IP is already past the opcode) from a parked Select (whose saved IP
        // is rewound to the Select opcode).
        let location_ip = fiber.failure_ip.unwrap_or(fiber.ip);
        let location = self
            .program
            .debug_info
            .lookup(location_ip as u32)
            .or_else(|| self.program.debug_info.lookup(fiber.ip as u32));
        let mut stack = self.call_stack_names_for(&frames);
        if stack.is_empty() {
            if let Some(name) = self.function_name_for_ip(fiber.ip) {
                stack.push(name);
            }
        }
        self.error_context = Some(ErrorContext { location, stack });
    }

    /// Get a detailed, value-carrying snapshot of the fiber scheduler.
    ///
    /// Captures every fiber and channel with their live contents (as
    /// [`RichValue`]s), for fiber-mode debugging/visualization. Fibers and
    /// channels are sorted by id so the output is deterministic regardless of
    /// the scheduler's internal `HashMap` ordering.
    pub fn scheduler_snapshot(&self) -> SchedulerSnapshot {
        // The currently-running fiber's live context lives in `self.{ip,stack,
        // locals,call_stack}`, not in its parked `Fiber` struct (which holds the
        // last-saved state). Surface the live state for it so a mid-step
        // snapshot is accurate, and resolve its frame function names from debug
        // info. Parked fibers are read straight from their `Fiber`.
        let current = self.scheduler.current;
        let mut rich_values = RichValueBuilder::new();
        let mut fibers: Vec<FiberStateSnapshot> = self
            .scheduler
            .fibers
            .values()
            .map(|f| {
                let is_current = Some(f.id) == current;
                // The running fiber's live operand stack/locals/ip live in
                // `self.*`; parked fibers are read from their `Fiber` struct.
                let (ip, stack_src, locals_src) = if is_current {
                    (self.ip, &self.stack, &self.locals)
                } else {
                    (f.ip, &f.stack, &f.locals)
                };
                // Only the running fiber has native call frames (with a func
                // offset we can resolve to a name); parked fibers expose just
                // the return/base addresses.
                let call_stack = if is_current {
                    self.call_stack
                        .iter()
                        .map(|frame| FiberFrameSnapshot {
                            return_addr: frame.return_addr,
                            locals_base: frame.locals_base,
                            function_name: self
                                .program
                                .debug_info
                                .function_name_at(frame.func_offset as u32)
                                .map(|s| s.to_string()),
                        })
                        .collect()
                } else {
                    f.call_stack
                        .iter()
                        .map(|frame| FiberFrameSnapshot {
                            return_addr: frame.return_addr,
                            locals_base: frame.locals_base,
                            function_name: None,
                        })
                        .collect()
                };
                FiberStateSnapshot {
                    id: f.id,
                    state: f.state.clone(),
                    ip,
                    stack: stack_src
                        .iter()
                        .map(|value| rich_values.convert(value))
                        .collect(),
                    locals: locals_src
                        .iter()
                        .map(|value| rich_values.convert(value))
                        .collect(),
                    call_stack,
                    result: f.result.as_ref().map(|value| rich_values.convert(value)),
                }
            })
            .collect();
        fibers.sort_by_key(|f| f.id);

        let mut channels: Vec<ChannelStateSnapshot> = self
            .scheduler
            .channels
            .values()
            .map(|c| ChannelStateSnapshot {
                id: c.id,
                buffer: c
                    .buffer
                    .iter()
                    .map(|value| rich_values.convert(value))
                    .collect(),
                capacity: c.capacity,
                receivers: c.receivers.iter().copied().collect(),
                senders: c
                    .senders
                    .iter()
                    .map(|(id, value)| (*id, rich_values.convert(value)))
                    .collect(),
                closed: c.closed,
            })
            .collect();
        channels.sort_by_key(|c| c.id);

        SchedulerSnapshot {
            fibers,
            channels,
            current_fiber_id: self.scheduler.current,
            ready_queue: self.scheduler.ready_queue_ids(),
        }
    }

    // ==================== Stepping Methods ====================

    /// Initialize the VM at entry point without executing
    pub fn prepare(&mut self) {
        self.ip = self.program.entry_point;
        self.execution_state = ExecutionState::Ready;
        self.step_context.clear();
        self.last_breakpoint_line = None;
        self.fiber_runtime_started = false;
    }

    /// Get the current execution state
    pub fn get_execution_state(&self) -> &ExecutionState {
        &self.execution_state
    }

    /// Get the pause flag for external pause requests
    pub fn get_pause_flag(&self) -> PauseFlag {
        self.pause_flag.clone()
    }

    /// Request a pause (can be called from another thread)
    pub fn request_pause(&self) {
        self.pause_flag.request();
    }

    /// Execute a single bytecode instruction
    pub fn step_instruction(&mut self) -> StepOutcome {
        self.error_context = None;
        // Check pause request first
        if self.pause_flag.check_and_clear() {
            let (line, column) = self.get_current_location().unwrap_or((0, 0));
            self.execution_state = ExecutionState::Suspended {
                line,
                column,
                ip: self.ip,
            };
            return StepOutcome::Paused {
                line,
                column,
                ip: self.ip,
            };
        }

        // Fiber mode: bootstrap the runtime on the first step, then (if the
        // current fiber has parked/finished) switch to the next runnable fiber
        // before checking breakpoints/executing. This is what makes stepping
        // drive the scheduler across fibers exactly as `run_inner` does.
        self.ensure_fiber_runtime_started();
        if let Some(terminal) = self.pump_scheduler() {
            self.execution_state = match &terminal {
                StepOutcome::Finished { exit_code } => ExecutionState::Finished {
                    exit_code: *exit_code,
                },
                StepOutcome::Error { message } => ExecutionState::Error {
                    message: message.clone(),
                    location: self.get_current_location(),
                },
                _ => self.execution_state.clone(),
            };
            return terminal;
        }

        // Check cooperative stop
        if let Some(ref check) = self.stop_check {
            if check() {
                self.execution_state = ExecutionState::Error {
                    message: "Execution stopped by user".to_string(),
                    location: self.get_current_location(),
                };
                return StepOutcome::Error {
                    message: "Execution stopped by user".to_string(),
                };
            }
        }

        // Check breakpoints (only if we have any set)
        if !self.breakpoints.is_empty() {
            if let Some((line, column)) = self.get_current_location() {
                if self.breakpoints.contains(&line) && self.last_breakpoint_line != Some(line) {
                    self.last_breakpoint_line = Some(line);
                    self.execution_state = ExecutionState::Paused {
                        line,
                        column,
                        ip: self.ip,
                    };
                    return StepOutcome::Breakpoint {
                        line,
                        column,
                        ip: self.ip,
                    };
                } else if !self.breakpoints.contains(&line) {
                    self.last_breakpoint_line = None;
                }
            }
        }

        // Check if at end of program
        if self.ip >= self.program.code.len() {
            self.restore_main_fiber_state();
            self.execution_state = ExecutionState::Finished { exit_code: 0 };
            return StepOutcome::Finished { exit_code: 0 };
        }

        // Execute one instruction
        self.maybe_collect_gc();
        self.execution_state = ExecutionState::Running;
        let opcode_ip = self.ip;
        match self.execute_one() {
            Ok(Some(exit_code)) => {
                self.restore_main_fiber_state();
                self.execution_state = ExecutionState::Finished { exit_code };
                StepOutcome::Finished { exit_code }
            }
            Ok(None) => {
                self.maybe_preempt_fiber();
                StepOutcome::Continue
            }
            Err(e) => {
                self.capture_error_context_at(opcode_ip);
                self.scheduler.fail_current(e.clone());
                self.execution_state = ExecutionState::Error {
                    message: e.clone(),
                    location: self.get_current_location(),
                };
                StepOutcome::Error { message: e }
            }
        }
    }

    /// Step to the next source line
    pub fn step_line(&mut self) -> StepOutcome {
        let start_line = self.get_current_location().map(|(l, _)| l);
        self.step_context
            .start(StepMode::Line, start_line, self.call_stack.len());
        self.run_until_step_complete()
    }

    /// Step into function calls (same as step_line, naturally enters functions)
    pub fn step_into(&mut self) -> StepOutcome {
        self.step_line()
    }

    /// Step over function calls (execute until same or lower call depth and line changed)
    pub fn step_over(&mut self) -> StepOutcome {
        let start_line = self.get_current_location().map(|(l, _)| l);
        self.step_context
            .start(StepMode::Over, start_line, self.call_stack.len());
        self.run_until_step_complete()
    }

    /// Step out of current function (execute until call depth decreases)
    pub fn step_out(&mut self) -> StepOutcome {
        if self.call_stack.is_empty() {
            // At top level, run to completion
            return self.continue_execution();
        }
        let start_line = self.get_current_location().map(|(l, _)| l);
        self.step_context
            .start(StepMode::Out, start_line, self.call_stack.len());
        self.run_until_step_complete()
    }

    /// Continue execution until breakpoint or completion
    pub fn continue_execution(&mut self) -> StepOutcome {
        self.step_context.clear();
        // Note: Don't clear last_breakpoint_line here - we need to remember
        // which breakpoint we just stopped at to avoid hitting it again immediately

        loop {
            match self.step_instruction() {
                StepOutcome::Continue => continue,
                outcome => return outcome,
            }
        }
    }

    /// Run until step operation completes
    fn run_until_step_complete(&mut self) -> StepOutcome {
        loop {
            let outcome = self.step_instruction();
            match &outcome {
                StepOutcome::Continue => {
                    // Check if step is complete
                    let current_line = self.get_current_location().map(|(l, _)| l);
                    let current_depth = self.call_stack.len();
                    if self.step_context.is_complete(current_line, current_depth) {
                        self.step_context.clear();
                        if let Some((line, column)) = self.get_current_location() {
                            return StepOutcome::StepCompleted {
                                line,
                                column,
                                ip: self.ip,
                            };
                        }
                    }
                }
                _ => {
                    // Breakpoint, Pause, Finished, Error - return immediately
                    self.step_context.clear();
                    return outcome;
                }
            }
        }
    }

    /// Get a detailed debug snapshot with type information
    pub fn get_debug_snapshot(&self) -> DebugSnapshot {
        let mut rich_values = RichValueBuilder::new();

        let stack: Vec<ValueInfo> = self
            .stack
            .iter()
            .map(|v| {
                let rich_value = rich_values.convert(v);
                ValueInfo::with_rich_value(
                    rich_value.display_summary(),
                    v.type_name().to_string(),
                    rich_value,
                )
            })
            .collect();

        // Get local names from debug info at current IP
        let local_names = self.program.debug_info.get_local_names_at(self.ip as u32);
        let locals: Vec<LocalInfo> = self
            .locals
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let rich_value = rich_values.convert(v);
                LocalInfo {
                    slot: i,
                    name: local_names.get(&(i as u16)).map(|s| s.to_string()),
                    value: ValueInfo::with_rich_value(
                        rich_value.display_summary(),
                        v.type_name().to_string(),
                        rich_value,
                    ),
                }
            })
            .collect();

        let call_stack: Vec<CallFrameInfo> = self
            .call_stack
            .iter()
            .map(|frame| CallFrameInfo {
                function_name: self
                    .program
                    .debug_info
                    .function_name_at(frame.func_offset as u32)
                    .map(|s| s.to_string()),
                return_addr: frame.return_addr,
                source_location: self.program.debug_info.lookup(frame.return_addr as u32),
            })
            .collect();

        DebugSnapshot {
            state: self.execution_state.clone(),
            ip: self.ip,
            location: self.get_current_location(),
            stack,
            locals,
            call_stack,
            output: self.output.clone(),
        }
    }

    // ==================== End Stepping Methods ====================
}

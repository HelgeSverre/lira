//! Lira VM Core
//!
//! Stack-based bytecode interpreter with fiber support.
//! See docs/lira/12-vm-runtime.md for the full specification.

mod callback;
mod debug;
mod exec;
mod select;
mod syscall;
#[cfg(test)]
mod tests;

use crate::bytecode::Program;
use crate::collections::{HashMap, HashSet};
#[cfg(not(feature = "std"))]
use crate::cycle_gc::CycleCollector;
use crate::cycle_gc::CycleGcStats;
use crate::debug::{ExecutionState, PauseFlag, StepContext, StepOutcome};
use crate::fiber::{FiberEvent, FiberEventQueue, Scheduler};
use crate::heap::Gc;
#[cfg(feature = "std")]
use crate::heap::GcCell;
use crate::host::HostRegistry;
use crate::platform::Platform;
use crate::runtime::{Runtime, SandboxPolicy};
#[cfg(feature = "std")]
use crate::value::TupleData;
use crate::value::{ClosureData, FiberId, Value};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
#[cfg(feature = "std")]
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt::{self, Write as _};
use lira_core::opcode::Opcode;

/// Maximum backing storage allocated by one array or tuple construction.
///
/// Bytecode is an external input format, so a malformed `NewArray` or
/// `NewTuple` operand must fail before it can ask the allocator for most of the
/// address space. Mutable array growth observes the same per-collection cap.
const MAX_COLLECTION_ALLOCATION_BYTES: usize = 16 * 1024 * 1024;
const MAX_COLLECTION_ELEMENTS: usize =
    MAX_COLLECTION_ALLOCATION_BYTES / core::mem::size_of::<Value>();

/// Captured output is retained in both raw-stream and logical-line form for
/// compatibility with the public test/debug APIs. Bound both representations
/// so hostile programs cannot exhaust the host by printing indefinitely.
const MAX_CAPTURE_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_CAPTURE_OUTPUT_LINES: usize = 100_000;

/// Type alias for output callback function
pub type OutputCallback = Box<dyn FnMut(&str) + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputRenderFailure {
    Limit,
    Allocation,
}

struct BoundedOutputString {
    text: String,
    failure: Option<OutputRenderFailure>,
}

impl BoundedOutputString {
    fn new() -> Self {
        Self {
            text: String::new(),
            failure: None,
        }
    }
}

impl fmt::Write for BoundedOutputString {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let Some(new_len) = self.text.len().checked_add(text.len()) else {
            self.failure = Some(OutputRenderFailure::Limit);
            return Err(fmt::Error);
        };
        if new_len > MAX_CAPTURE_OUTPUT_BYTES {
            self.failure = Some(OutputRenderFailure::Limit);
            return Err(fmt::Error);
        }
        if self.text.try_reserve(text.len()).is_err() {
            self.failure = Some(OutputRenderFailure::Allocation);
            return Err(fmt::Error);
        }
        self.text.push_str(text);
        Ok(())
    }
}

fn render_output_value(value: &Value) -> Result<String, String> {
    let mut rendered = BoundedOutputString::new();
    if write!(&mut rendered, "{value}").is_err() {
        return Err(match rendered.failure {
            Some(OutputRenderFailure::Limit) => format!(
                "one printed value exceeded the {} byte output limit",
                MAX_CAPTURE_OUTPUT_BYTES
            ),
            Some(OutputRenderFailure::Allocation) => {
                "printed value could not be rendered within available memory".to_string()
            }
            None => "printed value could not be rendered".to_string(),
        });
    }
    Ok(rendered.text)
}

fn value_matches_type_id(value: &Value, type_id: u8) -> bool {
    match type_id {
        0 => matches!(value, Value::Null),
        1 => matches!(value, Value::Bool(_)),
        2 => matches!(value, Value::Int(_)),
        3 => matches!(value, Value::Float(_)),
        4 => matches!(value, Value::String(_)),
        5 => matches!(value, Value::Array(_)),
        6 => matches!(value, Value::Object(_) | Value::Struct(_)),
        7 => matches!(value, Value::Function(_) | Value::Closure(_)),
        8 => matches!(value, Value::Tuple(_)),
        9 => matches!(value, Value::Channel(_)),
        10 => matches!(value, Value::Interface(_)),
        _ => false,
    }
}

/// Validate the runtime's outer representation for aggregate/function casts.
///
/// The bytecode cast operand contains only the coarse type ID, so this check
/// intentionally does not claim to validate array element, function
/// signature, tuple element, channel payload, or nominal metadata.
fn validate_runtime_cast(value: &Value, type_id: u8) -> Result<(), String> {
    let expected = match type_id {
        5 => "array",
        7 => "function",
        8 => "tuple",
        9 => "channel",
        _ => return Ok(()),
    };

    if value_matches_type_id(value, type_id) {
        Ok(())
    } else {
        Err(format!("Cannot cast {} to {expected}", value.type_name()))
    }
}

/// Result of executing a single instruction
#[derive(Debug, Clone)]
pub enum StepResult {
    /// Execution continues (more instructions to run)
    Continue,
    /// Program halted normally with exit code
    Halted(i32),
    /// Runtime error occurred
    Error(String),
    /// Execution paused at a breakpoint
    BreakpointHit {
        /// Source line number (1-based)
        line: u32,
        /// Source column number (1-based)
        column: u32,
        /// Instruction pointer where we stopped
        ip: usize,
    },
    /// Execution stopped by user
    Stopped,
}

/// A runtime error with an optional source location.
///
/// The `message` is the bare error text (NOT location-prefixed); `line` and
/// `column` carry the source position recovered from the VM's debug info at
/// the point of failure, when available.
#[derive(Debug, Clone)]
pub struct RuntimeError {
    /// The bare error message (not prefixed with a location).
    pub message: String,
    /// Source line (1-based) where the error occurred, if known.
    pub line: Option<u32>,
    /// Source column (1-based) where the error occurred, if known.
    pub column: Option<u32>,
    /// Function-named call stack of the active fiber, innermost first
    /// (the failing function first, the entry point last). Empty when no
    /// function-symbol debug info is available to resolve against.
    pub stack: Vec<String>,
}

#[derive(Debug, Clone)]
struct ErrorContext {
    location: Option<(u32, u32)>,
    stack: Vec<String>,
}

/// Call frame for function calls
#[derive(Debug, Clone)]
struct CallFrame {
    /// Bytecode offset of the called function's entry point (for debug naming)
    func_offset: usize,
    /// Return address (instruction pointer to return to)
    return_addr: usize,
    /// Base pointer for local variables
    locals_base: usize,
    /// Number of local variables in this frame
    #[allow(dead_code)]
    local_count: usize,
    /// Base pointer for operand stack (to isolate caller's values)
    stack_base: usize,
    /// Captured values for this closure call (if any)
    captures: Option<Gc<ClosureData>>,
}

/// The Lira Virtual Machine
pub struct VM {
    /// The loaded program
    program: Program,
    /// Operand stack (used when running single-fiber mode)
    stack: Vec<Value>,
    /// Call stack
    call_stack: Vec<CallFrame>,
    /// Instruction pointer
    ip: usize,
    /// Local variables (flat array, indexed by frame base + slot)
    locals: Vec<Value>,
    /// Debug mode
    debug: bool,
    /// Fiber scheduler for concurrent execution
    scheduler: Scheduler,
    /// Whether we're running in fiber mode
    fiber_mode: bool,
    /// Runtime context for host primitives (file I/O, etc.)
    runtime: Runtime,
    /// Dynamic registry of host-provided functions invoked by `Opcode::CallHost`.
    host_registry: HostRegistry,
    /// Captured output (for testing)
    output: Vec<String>,
    /// Exact captured byte stream, including newline boundaries.
    output_raw: String,
    /// Whether the last logical line in `output` is unterminated.
    output_line_open: bool,
    /// Whether to capture output instead of printing
    capture_output: bool,
    /// Callback for streaming output
    output_callback: Option<OutputCallback>,
    /// Callback to check if execution should stop (for cooperative stopping)
    stop_check: Option<Box<dyn Fn() -> bool + Send>>,
    /// Breakpoint line numbers (1-based)
    breakpoints: HashSet<u32>,
    /// Track the last line we checked to avoid hitting same breakpoint repeatedly
    last_breakpoint_line: Option<u32>,
    /// Current execution state for debugging
    execution_state: ExecutionState,
    /// Stepping context for step operations
    step_context: StepContext,
    /// Pause request flag (thread-safe)
    pause_flag: PauseFlag,
    /// Shared queue for fiber/channel monitoring events
    fiber_events: Option<FiberEventQueue>,
    /// Fiber id of the main program (when running in fiber mode)
    main_fiber_id: FiberId,
    /// Whether the fiber runtime has been bootstrapped (main registered as a
    /// fiber and first-scheduled). Shared by `run_inner` and the stepping path
    /// so the bootstrap happens exactly once per execution.
    fiber_runtime_started: bool,
    /// Thread pool for offloading blocking syscalls (HTTP) so they run in
    /// parallel instead of stalling the single VM thread. Created lazily on the
    /// first offloaded call; programs without blocking I/O spawn no threads.
    #[cfg(feature = "std")]
    io_pool: Option<crate::io_pool::IoPool>,
    /// Exit code captured when the main fiber finishes
    main_exit_code: i32,
    /// State for the deterministic SplitMix64 select arbiter.
    select_rng: u64,
    /// True when sys_exit has been called, signaling a clean VM-level halt
    exit_requested: bool,
    /// Saved native call stacks per fiber. The VM-native `CallFrame` carries
    /// more state (stack base, captures) than the scheduler's `FiberCallFrame`,
    /// so each fiber's call stack is parked here across context switches.
    fiber_call_stacks: HashMap<FiberId, Vec<CallFrame>>,
    /// Count of cyclic-capable heap allocations (objects, arrays, closures)
    /// since startup. Drives the periodic auto-collection at the interpreter
    /// loop boundary (see [`VM::AUTO_COLLECT_INTERVAL`]).
    allocations: u64,
    /// Deterministic zero-`unsafe` trial-deletion cycle collector used in
    /// `no_std` builds where `Gc<T> = Rc<T>`.
    #[cfg(not(feature = "std"))]
    pub(super) cycle_gc: CycleCollector,
    /// Source context for the first runtime error, including errors reported
    /// by a parked child fiber after the root fiber has moved on.
    error_context: Option<ErrorContext>,
}

impl VM {
    const DEFAULT_SELECT_SEED: u64 = 0x6a09_e667_f3bc_c909;

    /// Maximum non-tail call nesting depth before the VM reports a stack
    /// overflow error instead of exhausting host memory.
    const MAX_CALL_DEPTH: usize = 10_000;

    /// Number of cyclic-capable heap allocations between automatic collections.
    ///
    /// Under `feature = "std"`, the tracing cycle collector is also driven
    /// implicitly by rust-gc's own allocation-threshold heuristic, and under
    /// `not(feature = "std")` this interval drives the VM-owned trial-deletion
    /// cycle collector. Driving collection from the interpreter loop boundary
    /// guarantees it happens at a point where no `GcCell` is borrowed (every
    /// `execute_*` handler releases its borrows before returning), making the
    /// trigger deterministic and independent of allocation-site timing.
    pub const AUTO_COLLECT_INTERVAL: u64 = 100_000;

    /// Record a cyclic-capable heap allocation (object, array, or closure).
    #[inline]
    fn note_allocation(&mut self) {
        self.allocations = self.allocations.wrapping_add(1);
    }

    /// Push a value onto the operand stack, registering any newly created
    /// cyclic-capable heap containers with the `no_std` cycle collector.
    #[inline]
    pub(super) fn push_tracked(&mut self, value: Value) {
        #[cfg(not(feature = "std"))]
        {
            let added = self.cycle_gc.track_value(&value);
            self.allocations = self.allocations.wrapping_add(added as u64);
        }
        self.stack.push(value);
    }

    /// Create a new VM with the given program using the default platform
    /// ([`crate::StdPlatform`] under `feature = "std"`, [`crate::NoopPlatform`]
    /// under `not(feature = "std")`).
    pub fn new(program: Program) -> Self {
        Self::with_runtime(program, Runtime::new())
    }

    /// Create a new VM backed by an embedder-supplied [`Platform`].
    pub fn with_platform(program: Program, platform: Box<dyn Platform>) -> Self {
        Self::with_runtime(program, Runtime::with_platform(platform))
    }

    fn with_runtime(program: Program, runtime: Runtime) -> Self {
        let scheduler = Scheduler::new();

        let select_rng = runtime
            .env_get("LIRA_SELECT_SEED")
            .and_then(|seed| seed.parse::<u64>().ok())
            .filter(|seed| *seed != 0)
            .unwrap_or(Self::DEFAULT_SELECT_SEED);

        #[cfg(not(feature = "std"))]
        let mut cycle_gc = CycleCollector::new();
        #[cfg(not(feature = "std"))]
        for constant in &program.constants {
            cycle_gc.track_value(constant);
        }

        Self {
            program,
            stack: Vec::with_capacity(4096),
            call_stack: Vec::with_capacity(4096),
            ip: 0,
            locals: Vec::with_capacity(4096),
            debug: false,
            scheduler,
            fiber_mode: false,
            fiber_runtime_started: false,
            #[cfg(feature = "std")]
            io_pool: None,
            runtime,
            host_registry: HostRegistry::new(),
            output: Vec::new(),
            output_raw: String::new(),
            output_line_open: false,
            capture_output: false,
            output_callback: None,
            stop_check: None,
            breakpoints: HashSet::new(),
            last_breakpoint_line: None,
            execution_state: ExecutionState::Ready,
            step_context: StepContext::new(),
            pause_flag: PauseFlag::new(),
            fiber_events: None,
            main_fiber_id: 0,
            main_exit_code: 0,
            select_rng,
            exit_requested: false,
            fiber_call_stacks: HashMap::new(),
            allocations: 0,
            #[cfg(not(feature = "std"))]
            cycle_gc,
            error_context: None,
        }
    }

    /// Enable fiber/channel event recording (used by the debugger / playground).
    /// Normal runs leave events disabled so unbounded events are not buffered
    /// when nothing is draining them.
    pub fn enable_fiber_events(&mut self) {
        if self.fiber_events.is_none() {
            let queue = Rc::new(RefCell::new(VecDeque::new()));
            self.scheduler.set_event_queue(Rc::clone(&queue));
            self.fiber_events = Some(queue);
        }
    }

    /// Attach a shared pause flag so an external controller (such as
    /// `DebugSession`) can pause the VM while it is running.
    pub fn set_pause_flag(&mut self, pause_flag: PauseFlag) {
        self.pause_flag = pause_flag;
    }

    /// Set the sandbox capability policy for this VM's runtime.
    pub fn set_sandbox_policy(&mut self, policy: SandboxPolicy) {
        self.runtime.set_sandbox_policy(policy);
    }

    /// Get the active sandbox capability policy for this VM's runtime.
    pub fn sandbox_policy(&self) -> SandboxPolicy {
        self.runtime.sandbox_policy()
    }

    /// Register a stateful (`FnMut`) host function callable via `extern fn`.
    pub fn register_host_fn<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: FnMut(&mut VM, &[Value]) -> Result<Value, String> + 'static,
    {
        self.host_registry.register(name, f);
    }

    /// Register a re-entrant (`Fn`) host function callable via `extern fn`.
    pub fn register_host_fn_shared<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(&mut VM, &[Value]) -> Result<Value, String> + 'static,
    {
        self.host_registry.register_shared(name, f);
    }

    /// Unregister a previously registered host function by symbol name.
    pub fn unregister_host_fn(&mut self, name: &str) -> bool {
        self.host_registry.unregister(name)
    }

    /// Return `true` if a host function is registered under `name`.
    pub fn has_host_fn(&self, name: &str) -> bool {
        self.host_registry.contains(name)
    }

    /// Access this VM's host function registry.
    pub fn host_registry(&self) -> &HostRegistry {
        &self.host_registry
    }

    /// Mutably access this VM's host function registry.
    pub fn host_registry_mut(&mut self) -> &mut HostRegistry {
        &mut self.host_registry
    }

    /// Replace this VM's host function registry.
    pub fn set_host_registry(&mut self, registry: HostRegistry) {
        self.host_registry = registry;
    }

    /// Enable output capture mode (for testing)
    pub fn set_capture_output(&mut self, capture: bool) {
        self.capture_output = capture;
    }

    /// Enable debug mode
    pub fn set_debug(&mut self, debug: bool) {
        self.debug = debug;
    }

    /// Get captured output
    pub fn get_output(&self) -> &[String] {
        &self.output
    }

    /// Get captured output as a single string
    pub fn get_output_string(&self) -> String {
        self.output_raw.clone()
    }

    fn capture_output_chunk(&mut self, text: &str, newline: bool) -> Result<(), String> {
        let additional = text
            .len()
            .checked_add(usize::from(newline))
            .ok_or_else(|| "captured output length overflowed".to_string())?;
        let new_len = self
            .output_raw
            .len()
            .checked_add(additional)
            .ok_or_else(|| "captured output length overflowed".to_string())?;
        if new_len > MAX_CAPTURE_OUTPUT_BYTES {
            return Err(format!(
                "captured output exceeded the {} byte limit",
                MAX_CAPTURE_OUTPUT_BYTES
            ));
        }

        let mut projected_open = self.output_line_open;
        let mut new_lines = 0_usize;
        for piece in text.split_inclusive('\n') {
            let terminates = piece.ends_with('\n');
            let segment = piece.strip_suffix('\n').unwrap_or(piece);
            if (!segment.is_empty() || terminates) && !projected_open {
                new_lines = new_lines
                    .checked_add(1)
                    .ok_or_else(|| "captured output line count overflowed".to_string())?;
                projected_open = true;
            }
            if terminates {
                projected_open = false;
            }
        }
        if newline && !projected_open {
            new_lines = new_lines
                .checked_add(1)
                .ok_or_else(|| "captured output line count overflowed".to_string())?;
        }
        if self
            .output
            .len()
            .checked_add(new_lines)
            .is_none_or(|count| count > MAX_CAPTURE_OUTPUT_LINES)
        {
            return Err(format!(
                "captured output exceeded the {} line limit",
                MAX_CAPTURE_OUTPUT_LINES
            ));
        }

        self.output_raw.try_reserve(additional).map_err(|_| {
            "captured output could not be retained within available memory".to_string()
        })?;
        self.output.try_reserve(new_lines).map_err(|_| {
            "captured output lines could not be retained within available memory".to_string()
        })?;

        let mut append = |segment: &str, terminates: bool| -> Result<(), String> {
            if !segment.is_empty() || terminates {
                if !self.output_line_open {
                    self.output.push(String::new());
                    self.output_line_open = true;
                }
                let line = self
                    .output
                    .last_mut()
                    .expect("an open captured output line must exist");
                line.try_reserve(segment.len()).map_err(|_| {
                    "captured output line could not be retained within available memory".to_string()
                })?;
                line.push_str(segment);
            }
            if terminates {
                self.output_line_open = false;
            }
            Ok(())
        };

        for piece in text.split_inclusive('\n') {
            let terminates = piece.ends_with('\n');
            let segment = piece.strip_suffix('\n').unwrap_or(piece);
            append(segment, terminates)?;
        }
        if newline {
            append("", true)?;
        }

        self.output_raw.push_str(text);
        if newline {
            self.output_raw.push('\n');
        }
        Ok(())
    }

    /// Enable fiber mode for concurrent execution
    pub fn set_fiber_mode(&mut self, enabled: bool) {
        self.fiber_mode = enabled;
    }

    /// Set an environment value visible only to this VM instance.
    pub fn set_env_override(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.runtime.set_env_override(name, value);
    }

    /// Set the deterministic seed used to arbitrate ready `select` arms.
    ///
    /// The VM uses SplitMix64, which is small, reproducible, and has no
    /// zero-state trap. A zero seed is mapped to the documented default so a
    /// caller cannot accidentally request a degenerate stream.
    pub fn set_select_seed(&mut self, seed: u64) {
        self.select_rng = if seed == 0 {
            Self::DEFAULT_SELECT_SEED
        } else {
            seed
        };
    }

    /// Set an output callback for streaming output during execution
    /// The callback is called with each output line as it's produced
    pub fn set_output_callback<F>(&mut self, callback: F)
    where
        F: FnMut(&str) + Send + 'static,
    {
        self.output_callback = Some(Box::new(callback));
    }

    /// Clear the output callback
    pub fn clear_output_callback(&mut self) {
        self.output_callback = None;
    }

    /// Set a callback to check if execution should stop
    /// The callback is called at the start of each instruction.
    /// If it returns true, execution stops with an error.
    pub fn set_stop_check<F>(&mut self, callback: F)
    where
        F: Fn() -> bool + Send + 'static,
    {
        self.stop_check = Some(Box::new(callback));
    }

    /// Clear the stop check callback
    pub fn clear_stop_check(&mut self) {
        self.stop_check = None;
    }

    /// Drain all pending fiber/channel events
    pub fn drain_fiber_events(&self) -> Vec<FiberEvent> {
        match self.fiber_events {
            Some(ref queue) => queue.borrow_mut().drain(..).collect(),
            None => Vec::new(),
        }
    }

    /// Bootstrap the fiber runtime exactly once: register the main program as a
    /// real fiber and schedule it as the running fiber, so its context is
    /// saved/restored across context switches. Idempotent and shared by both
    /// `run_inner` and the stepping path (`step_instruction`). A no-op outside
    /// fiber mode.
    fn ensure_fiber_runtime_started(&mut self) {
        if self.fiber_mode && !self.fiber_runtime_started {
            let main_id = self.scheduler.spawn(self.program.entry_point);
            self.main_fiber_id = main_id;
            // Pop main straight into the Running state and make it current.
            self.scheduler.schedule();
            self.ip = self.program.entry_point;
            self.fiber_runtime_started = true;
        }
    }

    /// Run a garbage collection pass on this VM.
    ///
    /// Under `not(feature = "std")`, executes the deterministic zero-`unsafe`
    /// trial-deletion cycle collector and returns exact [`CycleGcStats`].
    ///
    /// Under `feature = "std"`, triggers the thread-local tracing collector
    /// (`gc::force_collect()`) and returns [`CycleGcStats::default()`] because
    /// the `gc` crate does not maintain per-VM container counts.
    ///
    /// Must only be called when no VM heap container (`GcCell`) is mutably
    /// borrowed; in `no_std` builds any unexpectedly borrowed container is
    /// conservatively kept live rather than panicking.
    pub fn collect_garbage(&mut self) -> CycleGcStats {
        self.allocations = 0;
        #[cfg(feature = "std")]
        {
            crate::heap::force_collect();
            CycleGcStats::default()
        }
        #[cfg(not(feature = "std"))]
        {
            self.cycle_gc.collect()
        }
    }

    /// Return the number of currently live cyclic-capable heap containers
    /// tracked by this VM's `no_std` cycle collector.
    ///
    /// Includes both reachable containers and unreachable reference cycles not
    /// yet reclaimed by a collection pass.
    #[cfg(not(feature = "std"))]
    pub fn gc_live_containers(&self) -> usize {
        self.cycle_gc.live_containers()
    }

    /// Auto-collection safe point. Must only be called at an instruction
    /// boundary where no `GcCell` borrow guard is alive.
    #[inline]
    pub(super) fn maybe_collect_gc(&mut self) {
        if self.allocations >= Self::AUTO_COLLECT_INTERVAL {
            self.collect_garbage();
        }
    }

    /// Preemptively yield the current fiber when its instruction quantum expires
    /// and another fiber is ready to run (or becomes ready after harvesting I/O).
    #[inline]
    pub(super) fn maybe_preempt_fiber(&mut self) {
        if self.fiber_mode && self.scheduler.current.is_some() && self.scheduler.tick() {
            #[cfg(feature = "std")]
            if self.io_pending() > 0 {
                self.harvest_io();
            }
            if self.scheduler.has_ready() {
                self.save_fiber_state();
                self.scheduler.yield_current();
            } else {
                self.scheduler.reset_time_slice();
            }
        }
    }

    /// If the current fiber has parked/finished (`scheduler.current` is `None`),
    /// pick the next runnable fiber and load its execution context. Returns
    /// `Some(terminal)` when a fiber failed, the program is done (no runnable
    /// fibers, exit with the main fiber's code), or deadlocked; `None` when
    /// execution may proceed.
    ///
    /// Shared by both `run_inner` and the stepping path (`step_instruction`) so
    /// both drive the scheduler identically.
    pub(super) fn pump_scheduler(&mut self) -> Option<StepOutcome> {
        if let Some((fiber_id, message)) = self.scheduler.first_failure() {
            self.capture_fiber_failure_context(fiber_id);
            return Some(StepOutcome::Error { message });
        }

        if self.fiber_mode && self.scheduler.current.is_none() {
            // Wake fibers whose offloaded I/O completed, then pick one.
            #[cfg(feature = "std")]
            self.harvest_io();
            if self.scheduler.schedule().is_some() {
                self.load_fiber_state();
                return None;
            }
            // Nothing ready. If blocking I/O is in flight, wait for it (fibers
            // parked on I/O are not deadlocked), then schedule the woken fiber.
            #[cfg(feature = "std")]
            if self.io_pending() > 0 {
                match self.io_pool.as_mut().and_then(|p| p.wait_one()) {
                    Some(comp) => self.deliver_io(comp),
                    None => {
                        return Some(StepOutcome::Error {
                            message: "I/O pool terminated with work in flight".to_string(),
                        })
                    }
                }
                if self.scheduler.schedule().is_some() {
                    self.load_fiber_state();
                }
                return None;
            }
            if self.scheduler.is_deadlocked() {
                return Some(StepOutcome::Error {
                    message: "deadlock: all fibers are blocked".to_string(),
                });
            }
            if !self.scheduler.has_runnable() {
                self.restore_main_fiber_state();
                return Some(StepOutcome::Finished {
                    exit_code: self.main_exit_code,
                });
            }
        }
        None
    }

    /// Fetch and decode the opcode at the current instruction pointer,
    /// advancing `ip` past the opcode byte.
    ///
    /// Emits the per-instruction debug trace when `self.debug` is set. This is
    /// the shared decode step used by both `run()` and `execute_one()`; the
    /// caller is responsible for any bounds check on `ip` before calling.
    fn decode_next(&mut self) -> Result<Opcode, String> {
        let opcode_byte = self.program.code[self.ip];
        self.ip += 1;

        let opcode = Opcode::from_byte(opcode_byte).ok_or_else(|| {
            format!(
                "Invalid opcode: 0x{:02X} at offset {}",
                opcode_byte,
                self.ip - 1
            )
        })?;

        if self.debug {
            let stack_repr: Vec<String> = self.stack.iter().map(Value::debug_summary).collect();
            #[cfg(feature = "std")]
            eprintln!(
                "[VM] ip={:04} {:?} stack=[{}] locals={}",
                self.ip - 1,
                opcode,
                stack_repr.join(", "),
                self.locals.len()
            );
            #[cfg(not(feature = "std"))]
            {
                let trace = format!(
                    "[VM] ip={:04} {:?} stack=[{}] locals={}",
                    self.ip - 1,
                    opcode,
                    stack_repr.join(", "),
                    self.locals.len()
                );
                self.runtime.println_str(&trace);
            }
        }

        Ok(opcode)
    }

    /// Execute a single instruction, returning Some(exit_code) if halted
    fn execute_one(&mut self) -> Result<Option<i32>, String> {
        let opcode = self.decode_next()?;
        // Execute the opcode and return whether we should halt
        self.execute_opcode(opcode)
    }

    /// Run the program and return exit code.
    ///
    /// On a runtime error, the returned message is prefixed with the source
    /// location (`"line:column: message"`) when one can be recovered from the
    /// VM's debug info. Breakpoint-hit sentinels are passed through unchanged
    /// so downstream parsers (e.g. the playground) keep working.
    pub fn run(&mut self) -> Result<i32, String> {
        self.error_context = None;
        match self.run_inner() {
            Ok(code) => Ok(code),
            Err(msg) => {
                // Don't re-prefix breakpoint sentinels (parsed by callers).
                if msg.starts_with("Breakpoint hit at line ") {
                    return Err(msg);
                }
                // First line stays byte-compatible with the historical form
                // (`line:col: message`); the function-named call stack, when
                // available, is appended on subsequent lines.
                let context = self.error_context.clone();
                let location = context
                    .as_ref()
                    .and_then(|context| context.location)
                    .or_else(|| self.program.debug_info.lookup(self.ip as u32));
                let stack = context
                    .as_ref()
                    .map(|context| context.stack.as_slice())
                    .unwrap_or(&[]);
                let mut rendered = match location {
                    Some((line, col)) => format!("{}:{}: {}", line, col, msg),
                    None => msg,
                };
                let stack = if stack.is_empty() {
                    self.build_call_stack_names()
                } else {
                    stack.to_vec()
                };
                for name in stack {
                    rendered.push_str("\n  at ");
                    rendered.push_str(&name);
                }
                Err(rendered)
            }
        }
    }

    /// Offload a blocking syscall to the I/O pool and park the current fiber.
    /// The caller must have already popped the syscall's arguments; `job`
    /// carries the current fiber's id so the result routes back to it. `ip` is
    /// past the syscall, so the fiber resumes just after it with the result on
    /// its stack (pushed by [`Self::deliver_io`] when the pool completes).
    #[cfg(feature = "std")]
    fn offload_io(&mut self, job: crate::io_pool::IoJob) {
        self.save_fiber_state();
        let submit_result = self
            .io_pool
            .get_or_insert_with(crate::io_pool::IoPool::new)
            .submit(job);
        match submit_result {
            // Submitted: park the fiber; a completion will wake it.
            Ok(()) => self.scheduler.block_current_on_io(),
            // Pool unavailable (all workers gone): run the job inline on the VM
            // thread so the fiber is never stranded. The job closure is a plain
            // `FnOnce` — callable here — and re-inserts any checked-out handle.
            Err(job) => {
                self.load_fiber_state();
                let value = self.io_outcome_to_value((job.run)());
                self.stack.push(value);
            }
        }
    }

    /// Jobs submitted to the I/O pool but not yet harvested.
    #[cfg(feature = "std")]
    fn io_pending(&self) -> usize {
        self.io_pool.as_ref().map_or(0, |p| p.pending())
    }

    /// The fiber to park if a blocking syscall should be offloaded — `Some`
    /// only in fiber mode with a running fiber AND when backed by the default
    /// host `StdPlatform`. Custom `Platform` embedders and sequential programs
    /// execute syscalls inline through `self.runtime`.
    #[cfg(feature = "std")]
    fn io_offload_target(&self) -> Option<FiberId> {
        if self.fiber_mode && self.runtime.supports_io_offload() {
            self.scheduler.current
        } else {
            None
        }
    }

    /// Resolve a path to absolute on the VM thread before offloading an fs op,
    /// so a pool thread is unaffected by a concurrent `chdir` (cwd is
    /// process-global). Unlike `canonicalize`, this does not require the path to
    /// exist (needed for `mkdir`/`copy` destinations). Absolute paths pass through.
    #[cfg(feature = "std")]
    fn absolutize(&self, path: &str) -> String {
        let p = std::path::Path::new(path);
        if p.is_absolute() {
            return path.to_string();
        }
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(p).to_string_lossy().into_owned(),
            Err(_) => path.to_string(),
        }
    }

    /// Wake every fiber whose offloaded I/O has already completed.
    #[cfg(feature = "std")]
    fn harvest_io(&mut self) {
        let completed = match self.io_pool.as_mut() {
            Some(pool) => pool.drain_completed(),
            None => return,
        };
        for comp in completed {
            self.deliver_io(comp);
        }
    }

    /// Convert an offloaded syscall's completion into the `Value` it should
    /// yield, then wake the fiber. Runs on the VM thread, so it is the only
    /// place `Rc`/`Gc` values are built and handle registries are touched.
    #[cfg(feature = "std")]
    fn deliver_io(&mut self, comp: crate::io_pool::IoCompletion) {
        let value = self.io_outcome_to_value(comp.outcome);
        self.scheduler.wake_io(comp.fiber, value);
    }

    #[cfg(feature = "std")]
    fn io_outcome_to_value(&mut self, outcome: Result<crate::io_pool::IoValue, String>) -> Value {
        match outcome {
            Ok(v) => self.io_value_to_value(v),
            // Reserved for unexpected failures (a panicked job). Syscalls encode
            // their own error contracts inside `Ok(IoValue)`, so this is rare.
            Err(e) => Value::String(Rc::new(e)),
        }
    }

    /// Turn plain `IoValue` data into a runtime `Value`. Handle-carrying
    /// variants re-insert their checked-out `File`/`TcpStream` first (so a
    /// following syscall on the same handle checks out cleanly), then convert
    /// their inner result.
    #[cfg(feature = "std")]
    fn io_value_to_value(&mut self, v: crate::io_pool::IoValue) -> Value {
        use crate::io_pool::IoValue;
        match v {
            IoValue::Unit => Value::Null,
            IoValue::Int(n) => Value::Int(n),
            IoValue::Str(s) => Value::String(Rc::new(s)),
            IoValue::Bool(b) => Value::Bool(b),
            IoValue::Strs(items) => {
                let arr: Vec<Value> = items
                    .into_iter()
                    .map(|s| Value::String(Rc::new(s)))
                    .collect();
                Value::Array(Gc::new(GcCell::new(arr)))
            }
            IoValue::HttpResponse { status, body } => {
                let tuple = vec![Value::Int(status), Value::String(Rc::new(body))];
                Value::Tuple(Gc::new(GcCell::new(TupleData::sealed(tuple))))
            }
            IoValue::FileOpened(file) => {
                // Allocate the fd only now (open succeeded), so a failed open —
                // which yields Int(-1) instead — consumes no handle id.
                let fd = self.runtime.alloc_fd();
                self.runtime.insert_file(fd, file);
                Value::Int(fd)
            }
            IoValue::FileOp { fd, file, result } => {
                self.runtime.insert_file(fd, file);
                self.io_value_to_value(*result)
            }
            IoValue::TcpConnected(stream) => {
                let id = self.runtime.alloc_socket_id();
                self.runtime.insert_socket(id, stream);
                Value::Int(id)
            }
            IoValue::TcpOp { id, stream, result } => {
                self.runtime.insert_socket(id, stream);
                self.io_value_to_value(*result)
            }
        }
    }

    /// Run the program loop without attaching a source location to errors.
    ///
    /// This holds the actual execution loop; [`VM::run`] wraps it to prefix the
    /// location, and structured callers use it directly to recover the bare
    /// message alongside [`VM::get_current_location`].
    pub(crate) fn run_inner(&mut self) -> Result<i32, String> {
        self.error_context = None;
        // Start at entry point
        self.ip = self.program.entry_point;

        // In fiber mode, register the main program as a real fiber so its
        // context is saved/restored across context switches. Without this,
        // save_fiber_state/load_fiber_state silently drop main's state because
        // there is no "current" fiber. Shared with the stepping path; runs once.
        self.ensure_fiber_runtime_started();

        loop {
            if let Some(terminal) = self.pump_scheduler() {
                return match terminal {
                    StepOutcome::Finished { exit_code } => Ok(exit_code),
                    StepOutcome::Error { message } => Err(message),
                    _ => unreachable!("pump_scheduler only returns Finished or Error"),
                };
            }
            // Runnable exists (e.g. woken from I/O) but wasn't selected yet;
            // retry rather than falling through with no current fiber.
            if self.fiber_mode && self.scheduler.current.is_none() {
                continue;
            }

            // Check external pause/cancellation flag (e.g. playground timeout)
            if self.pause_flag.check_and_clear() {
                return Err("Execution interrupted".to_string());
            }

            // Check if we should stop (cooperative stopping)
            if let Some(ref check) = self.stop_check {
                if check() {
                    return Err("Execution stopped by user".to_string());
                }
            }

            // Check breakpoints (only if we have any set)
            if !self.breakpoints.is_empty() {
                if let Some((line, column)) = self.get_current_location() {
                    // Only trigger if we're on a breakpoint line AND it's different from last hit
                    // (to avoid stopping on the same breakpoint repeatedly)
                    if self.breakpoints.contains(&line) && self.last_breakpoint_line != Some(line) {
                        self.last_breakpoint_line = Some(line);
                        return Err(format!(
                            "Breakpoint hit at line {}, column {} (ip={})",
                            line, column, self.ip
                        ));
                    } else if !self.breakpoints.contains(&line) {
                        // Clear last breakpoint line when we move to a different line
                        self.last_breakpoint_line = None;
                    }
                }
            }

            if self.ip >= self.program.code.len() {
                self.restore_main_fiber_state();
                return Ok(0);
            }

            self.maybe_collect_gc();

            let opcode_ip = self.ip;
            let opcode = self.decode_next()?;

            match self.execute_opcode(opcode) {
                Ok(Some(exit_code)) => {
                    self.restore_main_fiber_state();
                    return Ok(exit_code);
                }
                Ok(None) => self.maybe_preempt_fiber(),
                Err(message) => {
                    self.capture_error_context_at(opcode_ip);
                    self.scheduler.fail_current(message.clone());
                    return Err(message);
                }
            }
        }
    }

    /// Save current execution state to the current fiber
    fn save_fiber_state(&mut self) {
        if let Some(current_id) = self.scheduler.current {
            if let Some(fiber) = self.scheduler.fibers.get_mut(&current_id) {
                fiber.ip = self.ip;
                fiber.stack = core::mem::take(&mut self.stack);
                fiber.locals = core::mem::take(&mut self.locals);
            }
            // The native call stack lives outside the scheduler's Fiber, so
            // stash it here so the next fiber starts with its own frames.
            self.fiber_call_stacks
                .insert(current_id, core::mem::take(&mut self.call_stack));
        }
    }

    /// Load execution state from the current fiber
    fn load_fiber_state(&mut self) {
        if let Some(current_id) = self.scheduler.current {
            if let Some(fiber) = self.scheduler.fibers.get_mut(&current_id) {
                self.ip = fiber.ip;
                self.stack = core::mem::take(&mut fiber.stack);
                self.locals = core::mem::take(&mut fiber.locals);
            }
            self.call_stack = self
                .fiber_call_stacks
                .remove(&current_id)
                .unwrap_or_default();
        }
    }

    /// Ensure the main fiber's top-level `locals`, `stack`, and `call_stack`
    /// live in `self` once execution completes in fiber mode.
    ///
    /// When main exits via `Opcode::Halt`, its state is already live in `self`.
    /// When main instead finishes via top-level `Opcode::Return` (so child
    /// fibers can continue running) or yields before a child halts, main's
    /// state was parked in `scheduler.fibers[main_fiber_id]`. Restoring it on
    /// completion ensures post-`run()` [`VM::call_value`] invocations see the
    /// same top-level state regardless of `fiber_mode`.
    pub(super) fn restore_main_fiber_state(&mut self) {
        if !self.fiber_runtime_started || self.scheduler.current == Some(self.main_fiber_id) {
            return;
        }
        // Preserve any non-main active fiber's state before loading main's so
        // `scheduler_snapshot()` remains accurate for every fiber.
        if self.scheduler.current.is_some() {
            self.save_fiber_state();
            self.scheduler.current = None;
        }
        if let Some(main_fiber) = self.scheduler.fibers.get(&self.main_fiber_id) {
            self.ip = main_fiber.ip;
            self.stack = main_fiber.stack.clone();
            self.locals = main_fiber.locals.clone();
        }
        if let Some(frames) = self.fiber_call_stacks.get(&self.main_fiber_id) {
            self.call_stack = frames.clone();
        } else {
            self.call_stack.clear();
        }
    }

    // Helper methods

    #[inline(always)]
    fn pop(&mut self) -> Result<Value, String> {
        let stack_base = self.stack_base();
        if self.stack.len() <= stack_base {
            return Err("Stack underflow".to_string());
        }
        self.stack
            .pop()
            .ok_or_else(|| "Stack underflow".to_string())
    }

    /// Start index of the top `count` operand-stack values, or an underflow
    /// error. Used with `Vec::drain` to move argument/capture blocks out of
    /// the stack in one go (they are already in declaration order), avoiding
    /// a per-call temporary Vec plus `reverse()`. The check is against the
    /// current frame's stack base so malformed bytecode can never drain into
    /// the caller's stack slots.
    #[inline(always)]
    fn stack_top_start(&self, count: usize) -> Result<usize, String> {
        let base = self.stack_base();
        if self.stack.len() < base + count {
            return Err("Stack underflow".to_string());
        }
        Ok(self.stack.len() - count)
    }

    /// Get the stack base for the current frame (to protect caller's values)
    #[inline(always)]
    fn stack_base(&self) -> usize {
        self.call_stack.last().map(|f| f.stack_base).unwrap_or(0)
    }

    #[inline(always)]
    fn check_call_depth(&self) -> Result<(), String> {
        if self.call_stack.len() >= Self::MAX_CALL_DEPTH {
            return Err(format!(
                "Call stack overflow (maximum depth {} exceeded)",
                Self::MAX_CALL_DEPTH
            ));
        }
        Ok(())
    }

    #[inline(always)]
    fn validate_code_offset(&self, offset: usize, context: &str) -> Result<usize, String> {
        let code_len = self.program.code.len();
        if offset >= code_len {
            return Err(format!(
                "{context} target {offset} is out of bounds for a {code_len} byte code section"
            ));
        }
        Ok(offset)
    }

    /// Compute the target of a relative jump and validate it lies within the
    /// code section. A jump past the end would otherwise fall through the
    /// interpreter loop and silently report a clean exit.
    #[inline(always)]
    fn compute_jump_target(&self, offset: i32) -> Result<usize, String> {
        let target = (self.ip as i64) + (offset as i64);
        if target < 0 {
            return Err("jump target out of bounds".to_string());
        }
        let target =
            usize::try_from(target).map_err(|_| "jump target out of bounds".to_string())?;
        self.validate_code_offset(target, "jump")
    }

    /// Fast pop of an int from the stack, enforcing `stack_base()` so a
    /// malformed function cannot read into its caller's operand stack.
    #[inline(always)]
    fn pop_int_fast(&mut self) -> Result<i64, String> {
        if self.stack.len() <= self.stack_base() {
            return Err("Stack underflow".to_string());
        }
        match self.stack.pop() {
            Some(Value::Int(n)) => Ok(n),
            Some(v) => Err(format!("Expected int, got {}", v.type_name())),
            None => Err("Stack underflow".to_string()),
        }
    }

    /// Fast pop of a float from the stack, enforcing `stack_base()`.
    #[inline(always)]
    fn pop_float_fast(&mut self) -> Result<f64, String> {
        if self.stack.len() <= self.stack_base() {
            return Err("Stack underflow".to_string());
        }
        match self.stack.pop() {
            Some(Value::Float(f)) => Ok(f),
            Some(v) => Err(format!("Expected float, got {}", v.type_name())),
            None => Err("Stack underflow".to_string()),
        }
    }
}

fn allocate_null_collection(kind: &str, size: Value) -> Result<Vec<Value>, String> {
    let Value::Int(size) = size else {
        return Err(format!("{kind} size must be an integer"));
    };
    let size = usize::try_from(size).map_err(|_| format!("{kind} size must be non-negative"))?;
    if size > MAX_COLLECTION_ELEMENTS {
        return Err(format!(
            "{kind} size exceeds VM collection limit of {MAX_COLLECTION_ELEMENTS} elements"
        ));
    }

    let mut elements = Vec::new();
    elements
        .try_reserve_exact(size)
        .map_err(|_| format!("{kind} allocation failed while creating {size} elements"))?;
    elements.resize(size, Value::Null);
    Ok(elements)
}

impl VM {
    #[inline(always)]
    fn read_u8(&mut self) -> Result<u8, String> {
        // `get` gives a single bounds check instead of indexing + separate len check.
        let value = *self
            .program
            .code
            .get(self.ip)
            .ok_or_else(|| "Unexpected end of bytecode".to_string())?;
        self.ip += 1;
        Ok(value)
    }

    #[inline(always)]
    fn read_u16(&mut self) -> Result<u16, String> {
        let ip = self.ip;
        let bytes = self
            .program
            .code
            .get(ip..ip + 2)
            .ok_or_else(|| "Unexpected end of bytecode".to_string())?;
        self.ip = ip + 2;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    #[inline(always)]
    fn read_u32(&mut self) -> Result<u32, String> {
        let ip = self.ip;
        let end = ip
            .checked_add(4)
            .ok_or_else(|| "Unexpected end of bytecode".to_string())?;
        let bytes = self
            .program
            .code
            .get(ip..end)
            .ok_or_else(|| "Unexpected end of bytecode".to_string())?;
        self.ip = end;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    #[inline(always)]
    fn read_i32(&mut self) -> Result<i32, String> {
        Ok(self.read_u32()? as i32)
    }

    #[inline(always)]
    fn locals_base(&self) -> usize {
        self.call_stack.last().map(|f| f.locals_base).unwrap_or(0)
    }

    fn values_equal(&self, a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a == b,
            (Value::Int(a), Value::Float(b)) => (*a as f64) == *b,
            (Value::Float(a), Value::Int(b)) => *a == (*b as f64),
            (Value::String(a), Value::String(b)) => a == b,
            _ => false,
        }
    }

    fn compare_values(&self, a: &Value, b: &Value) -> Result<i32, String> {
        match (a, b) {
            (Value::Int(a), Value::Int(b)) => Ok(a.cmp(b) as i32),
            (Value::Float(a), Value::Float(b)) => {
                if a.is_nan() || b.is_nan() {
                    Err("NaN is unordered".to_string())
                } else {
                    Ok(a.partial_cmp(b).unwrap() as i32)
                }
            }
            (Value::Int(a), Value::Float(b)) => {
                if b.is_nan() {
                    Err("NaN is unordered".to_string())
                } else {
                    let a = *a as f64;
                    Ok(a.partial_cmp(b).unwrap() as i32)
                }
            }
            (Value::Float(a), Value::Int(b)) => {
                if a.is_nan() {
                    Err("NaN is unordered".to_string())
                } else {
                    let b = *b as f64;
                    Ok(a.partial_cmp(&b).unwrap() as i32)
                }
            }
            (Value::String(a), Value::String(b)) => Ok(a.cmp(b) as i32),
            _ => Err(format!(
                "Cannot compare {} and {}",
                a.type_name(),
                b.type_name()
            )),
        }
    }
}

#[cfg(not(feature = "std"))]
impl Drop for VM {
    fn drop(&mut self) {
        // Release all VM-owned roots before running a final cycle collection so
        // cyclic structures held only by this VM are deterministically freed on
        // teardown while any value still held by external host Rust code stays
        // intact.
        self.stack.clear();
        self.locals.clear();
        self.call_stack.clear();
        self.fiber_call_stacks.clear();
        self.scheduler = Scheduler::new();
        self.program.constants.clear();
        self.host_registry = HostRegistry::new();
        self.cycle_gc.collect();
    }
}

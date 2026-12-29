//! Debug Session
//!
//! Thread-safe wrapper around VM for interactive debugging.
//! Provides high-level debugging operations for use by IDE integrations,
//! WebSocket sessions, and future DAP adapters.

use crate::bytecode::{load, Program};
use crate::debug::{DebugSnapshot, PauseFlag, StepOutcome};
use crate::fiber::FiberEvent;
use crate::runtime::SandboxPolicy;
use crate::vm::VM;
use crate::vm_snapshot::SchedulerSnapshot;
use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_or_recover<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_or_recover<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Session state for tracking what phase we're in
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SessionState {
    /// No program loaded
    #[default]
    Empty,
    /// Program loaded, ready to run
    Ready,
    /// Currently executing
    Running,
    /// Paused (at breakpoint or suspended)
    Paused,
    /// Execution finished
    Finished { exit_code: i32 },
    /// Error occurred
    Error { message: String },
}

/// Debug event emitted during execution
#[derive(Debug, Clone)]
pub enum DebugEvent {
    /// Execution state changed
    StateChanged(DebugSnapshot),
    /// Program produced output
    Output(String),
    /// Hit a breakpoint
    BreakpointHit { line: u32, column: u32, ip: usize },
    /// Step operation completed
    StepCompleted { line: u32, column: u32, ip: usize },
    /// Execution paused by user request
    Paused { line: u32, column: u32, ip: usize },
    /// Program finished normally
    Finished { exit_code: i32 },
    /// Runtime error occurred
    Error {
        message: String,
        location: Option<(u32, u32)>,
    },
}

/// Thread-safe debug session wrapping VM
pub struct DebugSession {
    /// The VM instance (None before program is loaded)
    vm: Mutex<Option<VM>>,
    /// Original source code
    source: RwLock<Option<String>>,
    /// Compiled bytecode
    bytecode: RwLock<Option<Vec<u8>>>,
    /// Current session state
    state: RwLock<SessionState>,
    /// Active breakpoints (line numbers)
    breakpoints: RwLock<Vec<u32>>,
    /// Pause flag (shared with VM for thread-safe pause requests)
    pause_flag: PauseFlag,
    /// Accumulated output
    output: RwLock<Vec<String>>,
    /// Whether to run the VM in fiber (concurrent) mode. When enabled, the
    /// program is driven to completion via the scheduler-aware `run()` path
    /// (the stepping path does not drive fibers), and the final scheduler state
    /// is exposed via [`DebugSession::scheduler_snapshot`].
    fiber_mode: RwLock<bool>,
    /// Sandbox capability policy applied to every VM built by this session.
    sandbox_policy: RwLock<SandboxPolicy>,
}

impl DebugSession {
    /// Create a new empty debug session
    pub fn new() -> Self {
        Self {
            vm: Mutex::new(None),
            source: RwLock::new(None),
            bytecode: RwLock::new(None),
            state: RwLock::new(SessionState::Empty),
            breakpoints: RwLock::new(Vec::new()),
            pause_flag: PauseFlag::new(),
            output: RwLock::new(Vec::new()),
            fiber_mode: RwLock::new(false),
            sandbox_policy: RwLock::new(SandboxPolicy::unrestricted()),
        }
    }

    /// Build a configured VM instance wired with this session's pause flag,
    /// fiber event channel, fiber mode, sandbox policy, and breakpoints.
    fn build_vm(&self, program: Program) -> VM {
        let mut vm = VM::new(program);
        vm.prepare();
        vm.set_capture_output(true);
        vm.set_fiber_mode(*read_or_recover(&self.fiber_mode));
        vm.set_sandbox_policy(*read_or_recover(&self.sandbox_policy));
        vm.set_pause_flag(self.pause_flag.clone());
        vm.enable_fiber_events();
        let breakpoints = read_or_recover(&self.breakpoints).clone();
        vm.set_breakpoints(breakpoints);
        vm
    }

    /// Set the sandbox capability policy for this session (also applied
    /// immediately to any already-loaded VM).
    pub fn set_sandbox_policy(&self, policy: SandboxPolicy) {
        *write_or_recover(&self.sandbox_policy) = policy;

        if let Some(ref mut vm) = *lock_or_recover(&self.vm) {
            vm.set_sandbox_policy(policy);
        }
    }

    /// Get the active sandbox capability policy for this session.
    pub fn sandbox_policy(&self) -> SandboxPolicy {
        *read_or_recover(&self.sandbox_policy)
    }

    /// Enable or disable fiber (concurrent) mode for subsequently loaded/started
    /// programs. Takes effect on the next `load`/`start`.
    pub fn set_fiber_mode(&self, enabled: bool) {
        *write_or_recover(&self.fiber_mode) = enabled;

        // Apply to an already-loaded VM so a toggle before the first run takes
        // effect without requiring a reload.
        if let Some(ref mut vm) = *lock_or_recover(&self.vm) {
            vm.set_fiber_mode(enabled);
        }
    }

    /// Whether fiber mode is currently enabled.
    pub fn is_fiber_mode(&self) -> bool {
        *read_or_recover(&self.fiber_mode)
    }

    /// Load source code and compile to bytecode
    /// Returns error message if compilation fails
    pub fn load(&self, source: &str, bytecode: Vec<u8>) -> Result<(), String> {
        // Store source
        *write_or_recover(&self.source) = Some(source.to_string());
        *write_or_recover(&self.bytecode) = Some(bytecode.clone());

        // Load bytecode into program
        let program = load(&bytecode)?;
        let vm = self.build_vm(program);

        // Store VM
        *lock_or_recover(&self.vm) = Some(vm);
        *write_or_recover(&self.state) = SessionState::Ready;

        Ok(())
    }

    /// Start or restart execution from the beginning
    pub fn start(&self) -> Result<DebugSnapshot, String> {
        let bytecode = read_or_recover(&self.bytecode)
            .as_ref()
            .ok_or("No program loaded")?
            .clone();

        // Reload the program to reset state
        let program = load(&bytecode)?;
        let vm = self.build_vm(program);

        // Clear output
        *write_or_recover(&self.output) = Vec::new();

        // Get initial snapshot
        let snapshot = vm.get_debug_snapshot();

        // Store VM
        *lock_or_recover(&self.vm) = Some(vm);
        *write_or_recover(&self.state) = SessionState::Ready;

        Ok(snapshot)
    }

    /// Continue execution until breakpoint or completion
    pub fn continue_execution(&self) -> Result<DebugEvent, String> {
        let mut vm_guard = lock_or_recover(&self.vm);
        let vm = vm_guard.as_mut().ok_or("No program loaded")?;

        *write_or_recover(&self.state) = SessionState::Running;

        let outcome = vm.continue_execution();
        let event = self.outcome_to_event(outcome, vm);

        // Update session state based on event
        self.update_state_from_event(&event);

        // Capture any new output
        self.capture_output(vm);

        Ok(event)
    }

    /// Run the program to completion via the scheduler-aware `run()` path.
    ///
    /// This is the fiber-mode execution path: unlike `continue_execution` (which
    /// loops the single-context stepping machinery), `run()` spawns `main` as a
    /// fiber and drives the scheduler, so `spawn`/channel/`select` programs
    /// actually run their fibers. On return, the final scheduler state is
    /// available via [`DebugSession::scheduler_snapshot`].
    pub fn run_to_completion(&self) -> Result<DebugEvent, String> {
        let mut vm_guard = lock_or_recover(&self.vm);
        let vm = vm_guard.as_mut().ok_or("No program loaded")?;

        *write_or_recover(&self.state) = SessionState::Running;

        let event = match vm.run() {
            Ok(exit_code) => DebugEvent::Finished { exit_code },
            Err(message) => DebugEvent::Error {
                message,
                location: vm.get_current_location(),
            },
        };

        self.update_state_from_event(&event);
        self.capture_output(vm);

        Ok(event)
    }

    /// Get a detailed, value-carrying snapshot of the fiber scheduler (fibers,
    /// channels, ready queue). `None` when no program is loaded.
    pub fn scheduler_snapshot(&self) -> Option<SchedulerSnapshot> {
        let vm_guard = lock_or_recover(&self.vm);
        vm_guard.as_ref().map(|vm| vm.scheduler_snapshot())
    }

    /// Execute a single bytecode instruction
    pub fn step_instruction(&self) -> Result<DebugEvent, String> {
        let mut vm_guard = lock_or_recover(&self.vm);
        let vm = vm_guard.as_mut().ok_or("No program loaded")?;

        *write_or_recover(&self.state) = SessionState::Running;

        let outcome = vm.step_instruction();
        let event = self.outcome_to_event(outcome, vm);

        self.update_state_from_event(&event);
        self.capture_output(vm);

        Ok(event)
    }

    /// Step to next source line
    pub fn step_line(&self) -> Result<DebugEvent, String> {
        let mut vm_guard = lock_or_recover(&self.vm);
        let vm = vm_guard.as_mut().ok_or("No program loaded")?;

        *write_or_recover(&self.state) = SessionState::Running;

        let outcome = vm.step_line();
        let event = self.outcome_to_event(outcome, vm);

        self.update_state_from_event(&event);
        self.capture_output(vm);

        Ok(event)
    }

    /// Step into function calls
    pub fn step_into(&self) -> Result<DebugEvent, String> {
        let mut vm_guard = lock_or_recover(&self.vm);
        let vm = vm_guard.as_mut().ok_or("No program loaded")?;

        *write_or_recover(&self.state) = SessionState::Running;

        let outcome = vm.step_into();
        let event = self.outcome_to_event(outcome, vm);

        self.update_state_from_event(&event);
        self.capture_output(vm);

        Ok(event)
    }

    /// Step over function calls
    pub fn step_over(&self) -> Result<DebugEvent, String> {
        let mut vm_guard = lock_or_recover(&self.vm);
        let vm = vm_guard.as_mut().ok_or("No program loaded")?;

        *write_or_recover(&self.state) = SessionState::Running;

        let outcome = vm.step_over();
        let event = self.outcome_to_event(outcome, vm);

        self.update_state_from_event(&event);
        self.capture_output(vm);

        Ok(event)
    }

    /// Step out of current function
    pub fn step_out(&self) -> Result<DebugEvent, String> {
        let mut vm_guard = lock_or_recover(&self.vm);
        let vm = vm_guard.as_mut().ok_or("No program loaded")?;

        *write_or_recover(&self.state) = SessionState::Running;

        let outcome = vm.step_out();
        let event = self.outcome_to_event(outcome, vm);

        self.update_state_from_event(&event);
        self.capture_output(vm);

        Ok(event)
    }

    /// Request a pause (can be called from another thread)
    pub fn pause(&self) {
        self.pause_flag.request();
    }

    /// Stop execution and reset
    pub fn stop(&self) {
        *lock_or_recover(&self.vm) = None;
        *write_or_recover(&self.state) = SessionState::Empty;
    }

    /// Set breakpoints (replaces all existing breakpoints)
    pub fn set_breakpoints(&self, lines: Vec<u32>) {
        *write_or_recover(&self.breakpoints) = lines.clone();

        // Apply to VM if loaded
        if let Some(ref mut vm) = *lock_or_recover(&self.vm) {
            vm.set_breakpoints(lines);
        }
    }

    /// Get current breakpoints
    pub fn get_breakpoints(&self) -> Vec<u32> {
        read_or_recover(&self.breakpoints).clone()
    }

    /// Get current session state
    pub fn get_state(&self) -> SessionState {
        read_or_recover(&self.state).clone()
    }

    /// Get debug snapshot (current VM state)
    pub fn get_snapshot(&self) -> Option<DebugSnapshot> {
        let vm_guard = lock_or_recover(&self.vm);
        vm_guard.as_ref().map(|vm| vm.get_debug_snapshot())
    }

    /// Get accumulated output
    pub fn get_output(&self) -> Vec<String> {
        read_or_recover(&self.output).clone()
    }

    /// Get the pause flag for external use
    pub fn get_pause_flag(&self) -> PauseFlag {
        self.pause_flag.clone()
    }

    /// Drain all pending fiber/channel events from the VM
    pub fn drain_fiber_events(&self) -> Vec<FiberEvent> {
        let vm_guard = lock_or_recover(&self.vm);
        if let Some(ref vm) = *vm_guard {
            vm.drain_fiber_events()
        } else {
            Vec::new()
        }
    }

    // Private helper methods

    fn outcome_to_event(&self, outcome: StepOutcome, vm: &VM) -> DebugEvent {
        match outcome {
            StepOutcome::Continue => DebugEvent::StateChanged(vm.get_debug_snapshot()),
            StepOutcome::Breakpoint { line, column, ip } => {
                DebugEvent::BreakpointHit { line, column, ip }
            }
            StepOutcome::Paused { line, column, ip } => DebugEvent::Paused { line, column, ip },
            StepOutcome::StepCompleted { line, column, ip } => {
                DebugEvent::StepCompleted { line, column, ip }
            }
            StepOutcome::Finished { exit_code } => DebugEvent::Finished { exit_code },
            StepOutcome::Error { message } => {
                let location = vm.get_current_location();
                DebugEvent::Error { message, location }
            }
        }
    }

    fn update_state_from_event(&self, event: &DebugEvent) {
        let new_state = match event {
            DebugEvent::StateChanged(_) => SessionState::Running,
            DebugEvent::Output(_) => return, // Don't change state for output
            DebugEvent::BreakpointHit { .. } => SessionState::Paused,
            DebugEvent::StepCompleted { .. } => SessionState::Paused,
            DebugEvent::Paused { .. } => SessionState::Paused,
            DebugEvent::Finished { exit_code } => SessionState::Finished {
                exit_code: *exit_code,
            },
            DebugEvent::Error { message, .. } => SessionState::Error {
                message: message.clone(),
            },
        };
        *write_or_recover(&self.state) = new_state;
    }

    fn capture_output(&self, vm: &VM) {
        let vm_output = vm.get_output();
        let mut output = write_or_recover(&self.output);
        if vm_output.len() > output.len() {
            for line in vm_output.iter().skip(output.len()) {
                output.push(line.clone());
            }
        }
    }
}

impl Default for DebugSession {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_creation() {
        let session = DebugSession::new();
        assert_eq!(session.get_state(), SessionState::Empty);
        assert!(session.get_snapshot().is_none());
    }

    #[test]
    fn test_breakpoint_management() {
        let session = DebugSession::new();

        // Set breakpoints
        session.set_breakpoints(vec![5, 10, 15]);
        assert_eq!(session.get_breakpoints(), vec![5, 10, 15]);

        // Update breakpoints
        session.set_breakpoints(vec![7]);
        assert_eq!(session.get_breakpoints(), vec![7]);
    }

    #[test]
    fn test_stop_resets_state() {
        let session = DebugSession::new();
        session.stop();
        assert_eq!(session.get_state(), SessionState::Empty);
    }

    fn make_bytecode(code: &[u8]) -> Vec<u8> {
        use lira_core::{BYTECODE_MAGIC, BYTECODE_VERSION};
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&BYTECODE_MAGIC.to_le_bytes());
        bytes.extend_from_slice(&BYTECODE_VERSION.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes()); // flags
        bytes.extend_from_slice(&0u32.to_le_bytes()); // entry_point
        bytes.extend_from_slice(&0u32.to_le_bytes()); // constant_count
        bytes.extend_from_slice(&0u32.to_le_bytes()); // function_count
        bytes.extend_from_slice(&(code.len() as u32).to_le_bytes());
        bytes.extend_from_slice(code);
        bytes.extend_from_slice(&0u32.to_le_bytes()); // line_count
        bytes.extend_from_slice(&0u32.to_le_bytes()); // filename_len
        bytes
    }

    #[test]
    fn test_pause_actually_pauses_running_vm() {
        use lira_core::opcode::Opcode;
        use std::thread;
        use std::time::Duration;

        // Infinite loop: Nop (@0); Jump -6 (@1..6 -> jumps back to @0)
        let rel = (-6i32).to_le_bytes();
        let code = [
            Opcode::Nop as u8,
            Opcode::Jump as u8,
            rel[0],
            rel[1],
            rel[2],
            rel[3],
        ];
        let bytecode = make_bytecode(&code);

        let session = DebugSession::new();
        session.load("while true {}", bytecode).expect("load");

        // 1. Direct session.pause() must pause the wired VM.
        session.pause();
        let event = session.continue_execution().expect("continue after pause");
        assert!(
            matches!(event, DebugEvent::Paused { .. }),
            "expected DebugEvent::Paused, got {event:?}"
        );
        assert_eq!(session.get_state(), SessionState::Paused);

        // 2. External thread requesting via session.get_pause_flag() must pause a running loop.
        let flag = session.get_pause_flag();
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            flag.request();
        });

        let event = session
            .continue_execution()
            .expect("continue until external pause");
        handle.join().expect("join");

        assert!(
            matches!(event, DebugEvent::Paused { .. }),
            "expected DebugEvent::Paused from external thread, got {event:?}"
        );
        assert_eq!(session.get_state(), SessionState::Paused);
    }

    #[test]
    fn test_debug_session_records_fiber_events() {
        use lira_core::opcode::Opcode;

        // Simple program that halts immediately; in fiber mode, spawning main
        // emits at least a FiberSpawned event.
        let bytecode = make_bytecode(&[Opcode::Halt as u8]);
        let session = DebugSession::new();
        session.set_fiber_mode(true);
        session.load("", bytecode).expect("load");

        let event = session.run_to_completion().expect("run");
        assert!(matches!(event, DebugEvent::Finished { exit_code: 0 }));
        assert!(
            !session.drain_fiber_events().is_empty(),
            "DebugSession should enable fiber event recording"
        );
    }
}

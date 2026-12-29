//! Live Interactive `.liui` UI Session
//!
//! Hosts a sandboxed, long-lived `liravm::VM` backed by the 38 `gui.*` host
//! functions from `stdlib/gui/` so declarative `.liui` apps run interactively
//! in the web playground over WebSocket.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lira_ui::{compile_to_lira, compile_to_lira_with_options, LowerOptions};
use lirac::SourceLoader;
use liravm::{PauseFlag, RuntimeError, SandboxPolicy, Value, VM};
use serde::{Deserialize, Serialize};

use crate::handlers::parse_error_message;
use crate::protocol::{CompileError, ErrorSeverity};

/// Maximum number of GUI apps per UI session.
pub const MAX_APPS: usize = 4;
/// Maximum number of windows per UI session.
pub const MAX_WINDOWS: usize = 16;
/// Maximum number of live widgets per UI session.
pub const MAX_WIDGETS: usize = 500;
/// Maximum number of stored properties + styles per widget.
pub const MAX_PROPS_PER_WIDGET: usize = 256;
/// Maximum number of children per container widget.
pub const MAX_CHILDREN_PER_WIDGET: usize = 256;
/// Maximum number of registered event callbacks per widget.
pub const MAX_EVENTS_PER_WIDGET: usize = 32;
/// Maximum byte length of a single string property, style value, or title.
pub const MAX_STRING_LEN: usize = 64 * 1024;

/// Default maximum bytecode instructions executed in a single init or event call.
const DEFAULT_MAX_INSTRUCTIONS_PER_CALL: u64 = 5_000_000;
/// Default wall-clock time limit for a single init or event call.
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Interval (in instructions) between wall-clock deadline checks.
const DEADLINE_CHECK_INTERVAL: u64 = 1024;

/// Payload attached to an incoming `UiEvent` from the frontend.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UiEventPayload {
    Str { value: String },
    Bool { value: bool },
    Float { value: f64 },
    Resize { width: i64, height: i64 },
}

/// Serializable snapshot of a top-level GUI window.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UiWindowSnapshot {
    pub id: i64,
    pub title: String,
    pub width: i64,
    pub height: i64,
    pub visible: bool,
    pub content_id: Option<i64>,
}

/// Serializable snapshot of a live GUI widget.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UiWidgetSnapshot {
    pub id: i64,
    pub kind: String,
    pub children: Vec<i64>,
    pub str_props: BTreeMap<String, String>,
    pub int_props: BTreeMap<String, i64>,
    pub float_props: BTreeMap<String, f64>,
    pub bool_props: BTreeMap<String, bool>,
    pub styles: BTreeMap<String, String>,
    pub events: Vec<String>,
}

/// Serializable snapshot of the entire live UI tree.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UiSnapshot {
    pub windows: Vec<UiWindowSnapshot>,
    pub widgets: BTreeMap<i64, UiWidgetSnapshot>,
    pub active_window: Option<i64>,
    pub running: bool,
    pub quit_requested: bool,
}

/// Result returned when starting a new `UiSession`.
#[derive(Debug, Clone)]
pub struct UiStartResult {
    pub snapshot: UiSnapshot,
    pub output: Vec<String>,
    pub bytecode_size: usize,
}

/// Result returned after dispatching a UI event.
#[derive(Debug, Clone)]
pub struct UiEventResult {
    pub snapshot: UiSnapshot,
    pub output: Vec<String>,
}

/// Failure when starting a `UiSession` (compile-time vs startup runtime error).
#[derive(Debug)]
pub enum UiStartError {
    Compile(Vec<CompileError>),
    Runtime {
        error: RuntimeError,
        output: Vec<String>,
        bytecode_size: usize,
    },
}

/// Failure when dispatching a UI event, preserving any `println` output
/// emitted before the runtime error occurred.
#[derive(Debug)]
pub struct UiEventError {
    pub error: RuntimeError,
    pub output: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventSignature {
    Void,
    Str,
    Bool,
    Float,
}

#[derive(Debug, Clone)]
struct EventHandler {
    signature: EventSignature,
    callback: Value,
}

#[derive(Debug, Clone)]
struct AppRecord {
    #[allow(dead_code)]
    name: String,
    icon: Option<String>,
    running: bool,
}

#[derive(Debug, Clone)]
struct WindowRecord {
    title: String,
    width: i64,
    height: i64,
    position: (i64, i64),
    visible: bool,
    closed: bool,
    content: Option<i64>,
    on_close: Option<Value>,
    on_resize: Option<Value>,
}

#[derive(Debug, Clone)]
struct WidgetRecord {
    kind: String,
    detached: bool,
    children: Vec<i64>,
    str_props: BTreeMap<String, String>,
    int_props: BTreeMap<String, i64>,
    float_props: BTreeMap<String, f64>,
    bool_props: BTreeMap<String, bool>,
    styles: BTreeMap<String, String>,
    events: BTreeMap<String, EventHandler>,
}

impl WidgetRecord {
    fn new(kind: String) -> Self {
        let mut bool_props = BTreeMap::new();
        bool_props.insert("visible".to_string(), true);
        bool_props.insert("enabled".to_string(), true);
        Self {
            kind,
            detached: false,
            children: Vec::new(),
            str_props: BTreeMap::new(),
            int_props: BTreeMap::new(),
            float_props: BTreeMap::new(),
            bool_props,
            styles: BTreeMap::new(),
            events: BTreeMap::new(),
        }
    }

    fn prop_count(&self) -> usize {
        self.str_props.len()
            + self.int_props.len()
            + self.float_props.len()
            + self.bool_props.len()
            + self.styles.len()
    }

    fn check_prop_capacity(&self, already_present: bool) -> Result<(), String> {
        if !already_present && self.prop_count() >= MAX_PROPS_PER_WIDGET {
            return Err(format!(
                "Widget property limit exceeded (maximum {MAX_PROPS_PER_WIDGET} properties per widget)"
            ));
        }
        Ok(())
    }
}

/// Shared mutable host state owned by `UiSession` and referenced by the 38
/// `gui.*` host functions registered on the live `VM`.
///
/// A single monotonic `next_handle_id` allocates globally unique handles across
/// apps, windows, and widgets so window events (`close`, `resize`) and widget
/// events (`click`, `change`, `Modal.close`) never collide.
#[derive(Debug, Default)]
struct PlaygroundGuiState {
    next_handle_id: i64,
    apps: BTreeMap<i64, AppRecord>,
    windows: BTreeMap<i64, WindowRecord>,
    widgets: BTreeMap<i64, WidgetRecord>,
    active_window: Option<i64>,
    focused_widget: Option<i64>,
    running: bool,
    quit_requested: bool,
}

impl PlaygroundGuiState {
    fn alloc_id(&mut self) -> i64 {
        self.next_handle_id += 1;
        self.next_handle_id
    }

    fn app_mut(&mut self, id: i64) -> Result<&mut AppRecord, String> {
        self.apps
            .get_mut(&id)
            .ok_or_else(|| format!("Unknown GUI app handle: {id}"))
    }

    fn window(&self, id: i64) -> Result<&WindowRecord, String> {
        self.windows
            .get(&id)
            .ok_or_else(|| format!("Unknown GUI window handle: {id}"))
    }

    fn window_mut(&mut self, id: i64) -> Result<&mut WindowRecord, String> {
        self.windows
            .get_mut(&id)
            .ok_or_else(|| format!("Unknown GUI window handle: {id}"))
    }

    fn widget(&self, id: i64) -> Result<&WidgetRecord, String> {
        self.widgets
            .get(&id)
            .ok_or_else(|| format!("Unknown GUI widget handle: {id}"))
    }

    fn widget_mut(&mut self, id: i64) -> Result<&mut WidgetRecord, String> {
        self.widgets
            .get_mut(&id)
            .ok_or_else(|| format!("Unknown GUI widget handle: {id}"))
    }

    fn refresh_active_window(&mut self) {
        if let Some(active) = self.active_window {
            if self
                .windows
                .get(&active)
                .is_some_and(|w| w.visible && !w.closed)
            {
                return;
            }
        }
        self.active_window = self
            .windows
            .iter()
            .find(|(_, w)| w.visible && !w.closed)
            .map(|(id, _)| *id);
    }

    fn is_referenced_elsewhere(&self, target_id: i64, ignore_parent: Option<i64>) -> bool {
        if self.windows.values().any(|w| w.content == Some(target_id)) {
            return true;
        }
        self.widgets
            .iter()
            .any(|(&id, w)| Some(id) != ignore_parent && w.children.contains(&target_id))
    }

    fn would_create_cycle(&self, parent_id: i64, child_id: i64) -> bool {
        if parent_id == child_id {
            return true;
        }
        let mut stack = vec![child_id];
        let mut visited = HashSet::new();
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            if id == parent_id {
                return true;
            }
            if let Some(w) = self.widgets.get(&id) {
                stack.extend(w.children.iter().copied());
            }
        }
        false
    }

    fn mark_detached_recursive(&mut self, id: i64, detached: bool) {
        let mut stack = vec![id];
        let mut visited = HashSet::new();
        while let Some(curr) = stack.pop() {
            if !visited.insert(curr) {
                continue;
            }
            if let Some(w) = self.widgets.get_mut(&curr) {
                w.detached = detached;
                stack.extend(w.children.iter().copied());
            }
        }
    }

    /// Reclaim widgets dropped by `clear_children` (such as `@if` / `@for` /
    /// `@when` branch swaps) so interactive apps never leak widget slots.
    fn reclaim_subtree(&mut self, root_id: i64) {
        let mut stack = vec![root_id];
        let mut visited = HashSet::new();
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            if self.is_referenced_elsewhere(id, None) {
                continue;
            }
            if self.focused_widget == Some(id) {
                self.focused_widget = None;
            }
            if let Some(removed) = self.widgets.remove(&id) {
                stack.extend(removed.children);
            }
        }
    }

    fn snapshot(&self) -> UiSnapshot {
        let windows = self
            .windows
            .iter()
            .map(|(&id, w)| UiWindowSnapshot {
                id,
                title: w.title.clone(),
                width: w.width,
                height: w.height,
                visible: w.visible && !w.closed,
                content_id: w.content,
            })
            .collect();

        let widgets = self
            .widgets
            .iter()
            .filter(|(_, w)| !w.detached)
            .map(|(&id, w)| {
                (
                    id,
                    UiWidgetSnapshot {
                        id,
                        kind: w.kind.clone(),
                        children: w.children.clone(),
                        str_props: w.str_props.clone(),
                        int_props: w.int_props.clone(),
                        float_props: w.float_props.clone(),
                        bool_props: w.bool_props.clone(),
                        styles: w.styles.clone(),
                        events: w.events.keys().cloned().collect(),
                    },
                )
            })
            .collect();

        UiSnapshot {
            windows,
            widgets,
            active_window: self.active_window,
            running: self.running && !self.quit_requested,
            quit_requested: self.quit_requested,
        }
    }
}

fn validate_str_len(value: &str, label: &str) -> Result<(), String> {
    if value.len() > MAX_STRING_LEN {
        return Err(format!(
            "{label} exceeds maximum allowed length of {MAX_STRING_LEN} bytes"
        ));
    }
    Ok(())
}

/// Shared execution budget checked on every VM instruction via `set_stop_check`.
struct ExecutionGuard {
    instructions: Arc<AtomicU64>,
    max_instructions: u64,
    deadline_ns: Arc<AtomicU64>,
    epoch: Instant,
    timeout: Duration,
    tripped_reason: Arc<std::sync::Mutex<Option<String>>>,
    pause_flag: PauseFlag,
}

impl ExecutionGuard {
    fn new(max_instructions: u64, timeout: Duration) -> Self {
        Self {
            instructions: Arc::new(AtomicU64::new(0)),
            max_instructions,
            deadline_ns: Arc::new(AtomicU64::new(u64::MAX)),
            epoch: Instant::now(),
            timeout,
            tripped_reason: Arc::new(std::sync::Mutex::new(None)),
            pause_flag: PauseFlag::new(),
        }
    }

    fn install_on(&self, vm: &mut VM) {
        vm.set_pause_flag(self.pause_flag.clone());

        let instructions = Arc::clone(&self.instructions);
        let max_instructions = self.max_instructions;
        let deadline_ns = Arc::clone(&self.deadline_ns);
        let epoch = self.epoch;
        let timeout = self.timeout;
        let tripped_reason = Arc::clone(&self.tripped_reason);

        vm.set_stop_check(move || {
            let count = instructions.fetch_add(1, Ordering::Relaxed) + 1;
            if count > max_instructions {
                if let Ok(mut reason) = tripped_reason.lock() {
                    if reason.is_none() {
                        *reason = Some(format!(
                            "UI execution exceeded per-call instruction limit ({max_instructions} instructions)"
                        ));
                    }
                }
                return true;
            }
            if count.is_multiple_of(DEADLINE_CHECK_INTERVAL) {
                let elapsed_ns = epoch.elapsed().as_nanos().min(u64::MAX as u128) as u64;
                if elapsed_ns >= deadline_ns.load(Ordering::Relaxed) {
                    if let Ok(mut reason) = tripped_reason.lock() {
                        if reason.is_none() {
                            *reason = Some(format!(
                                "UI execution timed out after {}ms",
                                timeout.as_millis()
                            ));
                        }
                    }
                    return true;
                }
            }
            false
        });
    }

    fn arm(&self) {
        self.pause_flag.clear();
        self.instructions.store(0, Ordering::Relaxed);
        let now_ns = self.epoch.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        let budget_ns = self.timeout.as_nanos().min(u64::MAX as u128) as u64;
        self.deadline_ns
            .store(now_ns.saturating_add(budget_ns), Ordering::Relaxed);
        if let Ok(mut reason) = self.tripped_reason.lock() {
            *reason = None;
        }
    }

    fn take_tripped_reason(&self) -> Option<String> {
        self.tripped_reason
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }
}

/// Sandboxed `SourceLoader` that restricts imports strictly to `.li` files
/// inside the repository's `stdlib/` directory.
struct StdlibOnlySourceLoader {
    canonical_stdlib: PathBuf,
}

impl StdlibOnlySourceLoader {
    fn new(stdlib_dir: &Path) -> Self {
        let canonical_stdlib = stdlib_dir
            .canonicalize()
            .unwrap_or_else(|_| stdlib_dir.to_path_buf());
        Self { canonical_stdlib }
    }

    fn resolve_safe_path(&self, path: &str) -> Option<PathBuf> {
        let candidate = Path::new(path);
        let canonical = candidate.canonicalize().ok()?;
        if canonical.starts_with(&self.canonical_stdlib) && canonical.is_file() {
            Some(canonical)
        } else {
            None
        }
    }
}

impl SourceLoader for StdlibOnlySourceLoader {
    fn exists(&self, path: &str) -> bool {
        self.resolve_safe_path(path).is_some()
    }

    fn read_to_string(&self, path: &str) -> Result<String, String> {
        let safe = self
            .resolve_safe_path(path)
            .ok_or_else(|| format!("Module not found or outside stdlib sandbox: {path}"))?;
        std::fs::read_to_string(safe).map_err(|e| e.to_string())
    }
}

/// Locate the repository `stdlib/` directory cleanly whether `lira-playground`
/// is launched from the repo root, `lira-playground/`, `lira-playground/backend`,
/// or a packaged binary directory.
pub fn find_stdlib_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("LIRA_STDLIB_DIR") {
        let p = PathBuf::from(dir);
        if p.join("gui").exists() || p.exists() {
            return p;
        }
    }

    let mut search_roots = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        search_roots.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            search_roots.push(parent.to_path_buf());
        }
    }
    search_roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")));

    for root in search_roots {
        for rel in ["stdlib", "../stdlib", "../../stdlib", "../../../stdlib"] {
            let candidate = root.join(rel);
            if candidate.join("gui").is_dir() {
                return candidate;
            }
        }
    }

    PathBuf::from("stdlib")
}

/// Lower and type-check a `.liui` source buffer without executing it.
pub fn check_ui_source(source: &str) -> Result<(), Vec<CompileError>> {
    let lowered = compile_to_lira(source).map_err(|err| vec![ui_error_to_compile_error(err)])?;
    let stdlib_dir = find_stdlib_dir();
    let stdlib_str = stdlib_dir.to_string_lossy().into_owned();
    let loader = StdlibOnlySourceLoader::new(&stdlib_dir);
    lirac::check_with_loader("<playground>.liui", &lowered, &stdlib_str, Box::new(loader))
        .map_err(|e| parse_error_message(&e))
}

/// Lower and type-check a `.liui` file on disk (used by CLI `--check-ui` sample
/// verification).
pub fn check_ui_file(path: &str) -> Result<(), String> {
    let source =
        std::fs::read_to_string(path).map_err(|e| format!("Failed to read {path}: {e}"))?;
    let lowered = lira_ui::compile_file_to_lira(path, &source, &LowerOptions::default())
        .map_err(|e| format!("{path}:{e}"))?;
    let stdlib_dir = find_stdlib_dir();
    let stdlib_str = stdlib_dir.to_string_lossy().into_owned();
    let loader = StdlibOnlySourceLoader::new(&stdlib_dir);
    lirac::check_with_loader(path, &lowered, &stdlib_str, Box::new(loader))
}

fn ui_error_to_compile_error(err: lira_ui::UiError) -> CompileError {
    CompileError {
        message: err.message,
        line: Some(err.line as u32),
        column: Some(err.column as u32),
        severity: ErrorSeverity::Error,
    }
}

/// Live interactive `.liui` session backed by a sandboxed `VM`.
pub struct UiSession {
    vm: VM,
    state: Rc<RefCell<PlaygroundGuiState>>,
    guard: ExecutionGuard,
    output_cursor: usize,
}

impl std::fmt::Debug for UiSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiSession")
            .field("output_cursor", &self.output_cursor)
            .finish_non_exhaustive()
    }
}

impl UiSession {
    /// Lower, compile, and start a live interactive `.liui` session.
    pub fn start(source: &str) -> Result<(Self, UiStartResult), UiStartError> {
        Self::start_with_limits(
            source,
            DEFAULT_MAX_INSTRUCTIONS_PER_CALL,
            DEFAULT_CALL_TIMEOUT,
        )
    }

    /// Start a live interactive `.liui` session with explicit per-call
    /// execution limits (primarily useful for deterministic timeout/budget tests).
    pub(crate) fn start_with_limits(
        source: &str,
        max_instructions: u64,
        timeout: Duration,
    ) -> Result<(Self, UiStartResult), UiStartError> {
        let options = LowerOptions {
            entry_fn: "build_ui".to_string(),
            emit_main_app: Some("Lira Playground".to_string()),
        };
        let lowered = compile_to_lira_with_options(source, &options)
            .map_err(|err| UiStartError::Compile(vec![ui_error_to_compile_error(err)]))?;

        let stdlib_dir = find_stdlib_dir();
        let stdlib_str = stdlib_dir.to_string_lossy().into_owned();
        let loader = StdlibOnlySourceLoader::new(&stdlib_dir);

        let bytecode = lirac::compile_with_loader(
            "<playground>.liui",
            &lowered,
            &stdlib_str,
            Box::new(loader),
        )
        .map_err(|e| UiStartError::Compile(parse_error_message(&e)))?;

        let bytecode_size = bytecode.len();
        let mut vm = liravm::create_vm(&bytecode).map_err(|message| UiStartError::Runtime {
            error: RuntimeError {
                message,
                line: None,
                column: None,
                stack: Vec::new(),
            },
            output: Vec::new(),
            bytecode_size,
        })?;

        vm.set_sandbox_policy(SandboxPolicy::sandboxed());
        vm.set_capture_output(true);

        let guard = ExecutionGuard::new(max_instructions, timeout);
        guard.install_on(&mut vm);

        let state = Rc::new(RefCell::new(PlaygroundGuiState::default()));
        register_gui_host_fns(&state, &mut vm);

        guard.arm();
        let run_result = vm.run();

        let output = vm.get_output().to_vec();
        let output_cursor = output.len();

        if let Err(raw_err) = run_result {
            let error = if let Some(reason) = guard.take_tripped_reason() {
                let (line, column) = vm
                    .get_current_location()
                    .map_or((None, None), |(l, c)| (Some(l), Some(c)));
                RuntimeError {
                    message: reason,
                    line,
                    column,
                    stack: Vec::new(),
                }
            } else {
                let (line, column) = vm
                    .get_current_location()
                    .map_or((None, None), |(l, c)| (Some(l), Some(c)));
                let message = strip_location_prefix(&raw_err, line, column);
                RuntimeError {
                    message,
                    line,
                    column,
                    stack: Vec::new(),
                }
            };
            return Err(UiStartError::Runtime {
                error,
                output,
                bytecode_size,
            });
        }

        // If the program created and showed windows without invoking `app.run()`,
        // mark the UI live as long as at least one window is visible and quit was not requested.
        {
            let mut gui = state.borrow_mut();
            gui.refresh_active_window();
            if !gui.quit_requested && gui.active_window.is_some() {
                gui.running = true;
            }
        }

        let snapshot = state.borrow().snapshot();
        let session = Self {
            vm,
            state,
            guard,
            output_cursor,
        };

        Ok((
            session,
            UiStartResult {
                snapshot,
                output,
                bytecode_size,
            },
        ))
    }

    /// Capture a fresh serializable snapshot of the live UI tree.
    pub fn snapshot(&self) -> UiSnapshot {
        self.state.borrow().snapshot()
    }

    /// Dispatch a user interaction event to the live UI session and return the
    /// updated `UiSnapshot` together with any newly captured stdout lines.
    pub fn dispatch_event(
        &mut self,
        widget_id: i64,
        event: &str,
        payload: Option<UiEventPayload>,
    ) -> Result<UiEventResult, UiEventError> {
        let is_window = self.state.borrow().windows.contains_key(&widget_id);
        let is_widget = self.state.borrow().widgets.contains_key(&widget_id);

        if !is_window && !is_widget {
            return Err(UiEventError {
                error: RuntimeError {
                    message: format!("Unknown UI target handle: {widget_id}"),
                    line: None,
                    column: None,
                    stack: Vec::new(),
                },
                output: Vec::new(),
            });
        }

        let invocation: Option<(Value, Vec<Value>)> = match event {
            "close" if is_window => {
                let mut gui = self.state.borrow_mut();
                let cb = if let Some(win) = gui.windows.get_mut(&widget_id) {
                    win.visible = false;
                    win.closed = true;
                    win.on_close.clone()
                } else {
                    None
                };
                gui.refresh_active_window();
                if gui.active_window.is_none() {
                    gui.running = false;
                }
                cb.map(|handler| (handler, Vec::new()))
            }

            "resize" => {
                if !is_window {
                    return Err(UiEventError {
                        error: RuntimeError {
                            message: format!(
                                "Resize event requires a window handle, got widget {widget_id}"
                            ),
                            line: None,
                            column: None,
                            stack: Vec::new(),
                        },
                        output: Vec::new(),
                    });
                }
                let Some(UiEventPayload::Resize { width, height }) = payload else {
                    return Err(UiEventError {
                        error: RuntimeError {
                            message: "Resize event requires a { kind: \"resize\", width, height } payload"
                                .to_string(),
                            line: None,
                            column: None,
                            stack: Vec::new(),
                        },
                        output: Vec::new(),
                    });
                };
                let mut gui = self.state.borrow_mut();
                let cb = if let Some(win) = gui.windows.get_mut(&widget_id) {
                    win.width = width.clamp(1, 16_384);
                    win.height = height.clamp(1, 16_384);
                    win.on_resize.clone()
                } else {
                    None
                };
                cb.map(|handler| {
                    (
                        handler,
                        vec![
                            Value::Int(width.clamp(1, 16_384)),
                            Value::Int(height.clamp(1, 16_384)),
                        ],
                    )
                })
            }

            "click" | "submit" | "close" => {
                let gui = self.state.borrow();
                let widget = gui.widget(widget_id).map_err(simple_event_err)?;
                if widget.detached {
                    return Err(simple_event_err(format!(
                        "Widget handle {widget_id} is detached"
                    )));
                }
                if event != "close" && widget.bool_props.get("enabled") == Some(&false) {
                    return Ok(UiEventResult {
                        snapshot: gui.snapshot(),
                        output: Vec::new(),
                    });
                }
                widget
                    .events
                    .get(event)
                    .map(|h| (h.callback.clone(), Vec::new()))
            }

            "focus" => {
                let mut gui = self.state.borrow_mut();
                let widget = gui.widget(widget_id).map_err(simple_event_err)?;
                if widget.detached {
                    return Err(simple_event_err(format!(
                        "Widget handle {widget_id} is detached"
                    )));
                }
                let cb = widget
                    .events
                    .get("focus")
                    .map(|h| (h.callback.clone(), Vec::new()));
                gui.focused_widget = Some(widget_id);
                cb
            }

            "blur" => {
                let mut gui = self.state.borrow_mut();
                let widget = gui.widget(widget_id).map_err(simple_event_err)?;
                if widget.detached {
                    return Err(simple_event_err(format!(
                        "Widget handle {widget_id} is detached"
                    )));
                }
                let cb = widget
                    .events
                    .get("blur")
                    .map(|h| (h.callback.clone(), Vec::new()));
                if gui.focused_widget == Some(widget_id) {
                    gui.focused_widget = None;
                }
                cb
            }

            "change" | "input" => {
                let mut gui = self.state.borrow_mut();
                let widget = gui.widget_mut(widget_id).map_err(simple_event_err)?;
                if widget.detached {
                    return Err(simple_event_err(format!(
                        "Widget handle {widget_id} is detached"
                    )));
                }
                if widget.bool_props.get("enabled") == Some(&false) {
                    return Ok(UiEventResult {
                        snapshot: gui.snapshot(),
                        output: Vec::new(),
                    });
                }
                if widget.kind == "text_field" && widget.bool_props.get("readonly") == Some(&true) {
                    return Ok(UiEventResult {
                        snapshot: gui.snapshot(),
                        output: Vec::new(),
                    });
                }

                // Update local widget state before invoking reactive callbacks.
                match (&payload, widget.kind.as_str()) {
                    (Some(UiEventPayload::Str { value }), "text_field") => {
                        validate_str_len(value, "TextField value").map_err(simple_event_err)?;
                        let present = widget.str_props.contains_key("text");
                        widget
                            .check_prop_capacity(present)
                            .map_err(simple_event_err)?;
                        widget.str_props.insert("text".to_string(), value.clone());
                    }
                    (Some(UiEventPayload::Bool { value }), "checkbox") => {
                        let present = widget.bool_props.contains_key("checked");
                        widget
                            .check_prop_capacity(present)
                            .map_err(simple_event_err)?;
                        widget.bool_props.insert("checked".to_string(), *value);
                    }
                    (Some(UiEventPayload::Float { value }), "slider") => {
                        if !value.is_finite() {
                            return Err(simple_event_err(
                                "Slider value must be a finite number".to_string(),
                            ));
                        }
                        let present = widget.float_props.contains_key("value");
                        widget
                            .check_prop_capacity(present)
                            .map_err(simple_event_err)?;
                        widget.float_props.insert("value".to_string(), *value);
                    }
                    _ => {}
                }

                let handler = widget
                    .events
                    .get(event)
                    .or_else(|| {
                        if event == "input" {
                            widget.events.get("change")
                        } else {
                            None
                        }
                    })
                    .cloned();

                match handler {
                    Some(h) => {
                        let args = build_event_args(h.signature, payload.as_ref())
                            .map_err(simple_event_err)?;
                        Some((h.callback, args))
                    }
                    None => None,
                }
            }

            other => {
                return Err(simple_event_err(format!("Unsupported UI event: '{other}'")));
            }
        };

        if let Some((callback, args)) = invocation {
            self.guard.arm();
            let call_res = self.vm.call_value_structured(callback, &args);
            let output = self.drain_new_output();
            if let Err(mut err) = call_res {
                if let Some(reason) = self.guard.take_tripped_reason() {
                    err.message = reason;
                }
                return Err(UiEventError { error: err, output });
            }
            return Ok(UiEventResult {
                snapshot: self.state.borrow().snapshot(),
                output,
            });
        }

        let output = self.drain_new_output();
        Ok(UiEventResult {
            snapshot: self.state.borrow().snapshot(),
            output,
        })
    }

    fn drain_new_output(&mut self) -> Vec<String> {
        let all = self.vm.get_output();
        if self.output_cursor >= all.len() {
            return Vec::new();
        }
        let new_lines = all[self.output_cursor..].to_vec();
        self.output_cursor = all.len();
        new_lines
    }
}

fn simple_event_err(message: String) -> UiEventError {
    UiEventError {
        error: RuntimeError {
            message,
            line: None,
            column: None,
            stack: Vec::new(),
        },
        output: Vec::new(),
    }
}

fn build_event_args(
    signature: EventSignature,
    payload: Option<&UiEventPayload>,
) -> Result<Vec<Value>, String> {
    match signature {
        EventSignature::Void => Ok(Vec::new()),
        EventSignature::Str => match payload {
            Some(UiEventPayload::Str { value }) => {
                validate_str_len(value, "String event payload")?;
                Ok(vec![Value::String(Rc::new(value.clone()))])
            }
            _ => Err("Event handler expects a string payload".to_string()),
        },
        EventSignature::Bool => match payload {
            Some(UiEventPayload::Bool { value }) => Ok(vec![Value::Bool(*value)]),
            _ => Err("Event handler expects a boolean payload".to_string()),
        },
        EventSignature::Float => match payload {
            Some(UiEventPayload::Float { value }) => {
                if !value.is_finite() {
                    return Err("Event payload float must be finite".to_string());
                }
                Ok(vec![Value::Float(*value)])
            }
            _ => Err("Event handler expects a float payload".to_string()),
        },
    }
}

fn strip_location_prefix(message: &str, line: Option<u32>, column: Option<u32>) -> String {
    if let (Some(line), Some(column)) = (line, column) {
        let prefix = format!("{line}:{column}: ");
        if let Some(rest) = message.strip_prefix(&prefix) {
            return rest.to_string();
        }
    }
    message.to_string()
}

/// Register all 38 `gui.*` host functions from `stdlib/gui/` on `vm`.
fn register_gui_host_fns(state: &Rc<RefCell<PlaygroundGuiState>>, vm: &mut VM) {
    register_app_fns(state, vm);
    register_window_fns(state, vm);
    register_widget_lifecycle_fns(state, vm);
    register_widget_prop_fns(state, vm);
    register_widget_event_fns(state, vm);
}

fn register_app_fns(state: &Rc<RefCell<PlaygroundGuiState>>, vm: &mut VM) {
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.app_new", move |_vm, args| match args {
            [Value::String(name)] => {
                validate_str_len(name, "App name")?;
                let mut gui = state.borrow_mut();
                if gui.apps.len() >= MAX_APPS {
                    return Err(format!("App limit exceeded (maximum {MAX_APPS} apps)"));
                }
                let id = gui.alloc_id();
                gui.apps.insert(
                    id,
                    AppRecord {
                        name: (**name).clone(),
                        icon: None,
                        running: false,
                    },
                );
                Ok(Value::Int(id))
            }
            _ => Err("gui.app_new expects (string)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.app_set_icon", move |_vm, args| match args {
            [Value::Int(app_id), Value::String(path)] => {
                validate_str_len(path, "App icon path")?;
                state.borrow_mut().app_mut(*app_id)?.icon = Some((**path).clone());
                Ok(Value::Null)
            }
            _ => Err("gui.app_set_icon expects (int, string)".to_string()),
        });
    }
    {
        // In the web playground, the WebSocket loop drives UI events, so
        // `gui.app_run` records that the app started running and returns
        // immediately, leaving the live VM ready for `UiEvent` callbacks.
        let state = Rc::clone(state);
        vm.register_host_fn("gui.app_run", move |_vm, args| match args {
            [Value::Int(app_id)] => {
                let mut gui = state.borrow_mut();
                let quit_requested = gui.quit_requested;
                let app = gui.app_mut(*app_id)?;
                if !quit_requested {
                    app.running = true;
                    gui.running = true;
                }
                Ok(Value::Null)
            }
            _ => Err("gui.app_run expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.app_quit", move |_vm, args| match args {
            [Value::Int(app_id)] => {
                let mut gui = state.borrow_mut();
                let app = gui.app_mut(*app_id)?;
                app.running = false;
                gui.running = false;
                gui.quit_requested = true;
                Ok(Value::Null)
            }
            _ => Err("gui.app_quit expects (int)".to_string()),
        });
    }
}

fn register_window_fns(state: &Rc<RefCell<PlaygroundGuiState>>, vm: &mut VM) {
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_new", move |_vm, args| match args {
            [Value::String(title), Value::Int(width), Value::Int(height)] => {
                validate_str_len(title, "Window title")?;
                let mut gui = state.borrow_mut();
                if gui.windows.len() >= MAX_WINDOWS {
                    return Err(format!(
                        "Window limit exceeded (maximum {MAX_WINDOWS} windows)"
                    ));
                }
                let id = gui.alloc_id();
                gui.windows.insert(
                    id,
                    WindowRecord {
                        title: (**title).clone(),
                        width: (*width).clamp(1, 16_384),
                        height: (*height).clamp(1, 16_384),
                        position: (0, 0),
                        visible: false,
                        closed: false,
                        content: None,
                        on_close: None,
                        on_resize: None,
                    },
                );
                Ok(Value::Int(id))
            }
            _ => Err("gui.window_new expects (string, int, int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_set_title", move |_vm, args| match args {
            [Value::Int(win_id), Value::String(title)] => {
                validate_str_len(title, "Window title")?;
                state.borrow_mut().window_mut(*win_id)?.title = (**title).clone();
                Ok(Value::Null)
            }
            _ => Err("gui.window_set_title expects (int, string)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_get_title", move |_vm, args| match args {
            [Value::Int(win_id)] => {
                let title = state.borrow().window(*win_id)?.title.clone();
                Ok(Value::String(Rc::new(title)))
            }
            _ => Err("gui.window_get_title expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_set_size", move |_vm, args| match args {
            [Value::Int(win_id), Value::Int(w), Value::Int(h)] => {
                let mut gui = state.borrow_mut();
                let win = gui.window_mut(*win_id)?;
                win.width = (*w).clamp(1, 16_384);
                win.height = (*h).clamp(1, 16_384);
                Ok(Value::Null)
            }
            _ => Err("gui.window_set_size expects (int, int, int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_get_width", move |_vm, args| match args {
            [Value::Int(win_id)] => Ok(Value::Int(state.borrow().window(*win_id)?.width)),
            _ => Err("gui.window_get_width expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_get_height", move |_vm, args| match args {
            [Value::Int(win_id)] => Ok(Value::Int(state.borrow().window(*win_id)?.height)),
            _ => Err("gui.window_get_height expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_set_position", move |_vm, args| match args {
            [Value::Int(win_id), Value::Int(x), Value::Int(y)] => {
                state.borrow_mut().window_mut(*win_id)?.position = (*x, *y);
                Ok(Value::Null)
            }
            _ => Err("gui.window_set_position expects (int, int, int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_show", move |_vm, args| match args {
            [Value::Int(win_id)] => {
                let mut gui = state.borrow_mut();
                let win = gui.window_mut(*win_id)?;
                win.visible = true;
                win.closed = false;
                gui.active_window = Some(*win_id);
                Ok(Value::Null)
            }
            _ => Err("gui.window_show expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_hide", move |_vm, args| match args {
            [Value::Int(win_id)] => {
                let mut gui = state.borrow_mut();
                gui.window_mut(*win_id)?.visible = false;
                gui.refresh_active_window();
                Ok(Value::Null)
            }
            _ => Err("gui.window_hide expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_close", move |_vm, args| match args {
            [Value::Int(win_id)] => {
                let mut gui = state.borrow_mut();
                let win = gui.window_mut(*win_id)?;
                win.visible = false;
                win.closed = true;
                gui.refresh_active_window();
                if gui.active_window.is_none() {
                    gui.running = false;
                }
                Ok(Value::Null)
            }
            _ => Err("gui.window_close expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_is_visible", move |_vm, args| match args {
            [Value::Int(win_id)] => {
                let gui = state.borrow();
                let win = gui.window(*win_id)?;
                Ok(Value::Bool(win.visible && !win.closed))
            }
            _ => Err("gui.window_is_visible expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_set_content", move |_vm, args| match args {
            [Value::Int(win_id), Value::Int(widget_id)] => {
                let mut gui = state.borrow_mut();
                let _ = gui.widget(*widget_id)?;
                gui.window_mut(*win_id)?.content = Some(*widget_id);
                gui.mark_detached_recursive(*widget_id, false);
                Ok(Value::Null)
            }
            _ => Err("gui.window_set_content expects (int, int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_on_close", move |_vm, args| match args {
            [Value::Int(win_id), handler] => {
                state.borrow_mut().window_mut(*win_id)?.on_close = Some(handler.clone());
                Ok(Value::Null)
            }
            _ => Err("gui.window_on_close expects (int, fn)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.window_on_resize", move |_vm, args| match args {
            [Value::Int(win_id), handler] => {
                state.borrow_mut().window_mut(*win_id)?.on_resize = Some(handler.clone());
                Ok(Value::Null)
            }
            _ => Err("gui.window_on_resize expects (int, fn)".to_string()),
        });
    }
}

fn register_widget_lifecycle_fns(state: &Rc<RefCell<PlaygroundGuiState>>, vm: &mut VM) {
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_create", move |_vm, args| match args {
            [Value::String(kind)] => {
                validate_str_len(kind, "Widget kind")?;
                let mut gui = state.borrow_mut();
                if gui.widgets.len() >= MAX_WIDGETS {
                    return Err(format!(
                        "Widget limit exceeded (maximum {MAX_WIDGETS} live widgets)"
                    ));
                }
                let id = gui.alloc_id();
                gui.widgets.insert(id, WidgetRecord::new((**kind).clone()));
                Ok(Value::Int(id))
            }
            _ => Err("gui.widget_create expects (string)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_destroy", move |_vm, args| match args {
            [Value::Int(id)] => {
                let mut gui = state.borrow_mut();
                let _ = gui.widget(*id)?;
                for parent in gui.widgets.values_mut() {
                    parent.children.retain(|child| child != id);
                }
                for win in gui.windows.values_mut() {
                    if win.content == Some(*id) {
                        win.content = None;
                    }
                }
                gui.reclaim_subtree(*id);
                Ok(Value::Null)
            }
            _ => Err("gui.widget_destroy expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_add_child", move |_vm, args| match args {
            [Value::Int(parent_id), Value::Int(child_id)] => {
                let mut gui = state.borrow_mut();
                let _ = gui.widget(*child_id)?;
                if gui.would_create_cycle(*parent_id, *child_id) {
                    return Err(format!(
                        "Cannot add widget {child_id} as child of {parent_id}: cycle detected"
                    ));
                }
                {
                    let parent = gui.widget_mut(*parent_id)?;
                    if parent.children.len() >= MAX_CHILDREN_PER_WIDGET {
                        return Err(format!(
                            "Container child limit exceeded (maximum {MAX_CHILDREN_PER_WIDGET} children)"
                        ));
                    }
                    parent.children.push(*child_id);
                }
                gui.mark_detached_recursive(*child_id, false);
                Ok(Value::Null)
            }
            _ => Err("gui.widget_add_child expects (int, int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_remove_child", move |_vm, args| match args {
            [Value::Int(parent_id), Value::Int(child_id)] => {
                let mut gui = state.borrow_mut();
                gui.widget_mut(*parent_id)?
                    .children
                    .retain(|id| id != child_id);
                if !gui.is_referenced_elsewhere(*child_id, None) {
                    gui.mark_detached_recursive(*child_id, true);
                }
                Ok(Value::Null)
            }
            _ => Err("gui.widget_remove_child expects (int, int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_clear_children", move |_vm, args| match args {
            [Value::Int(parent_id)] => {
                let mut gui = state.borrow_mut();
                let removed = std::mem::take(&mut gui.widget_mut(*parent_id)?.children);
                for child in removed {
                    gui.reclaim_subtree(child);
                }
                Ok(Value::Null)
            }
            _ => Err("gui.widget_clear_children expects (int)".to_string()),
        });
    }
}

fn register_widget_prop_fns(state: &Rc<RefCell<PlaygroundGuiState>>, vm: &mut VM) {
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_set_str_prop", move |_vm, args| match args {
            [Value::Int(id), Value::String(key), Value::String(value)] => {
                validate_str_len(key, "Property key")?;
                validate_str_len(value, "String property value")?;
                let mut gui = state.borrow_mut();
                let w = gui.widget_mut(*id)?;
                let present = w.str_props.contains_key(key.as_str());
                w.check_prop_capacity(present)?;
                w.str_props.insert((**key).clone(), (**value).clone());
                Ok(Value::Null)
            }
            _ => Err("gui.widget_set_str_prop expects (int, string, string)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_get_str_prop", move |_vm, args| match args {
            [Value::Int(id), Value::String(key)] => {
                let val = state
                    .borrow()
                    .widget(*id)?
                    .str_props
                    .get(key.as_str())
                    .cloned()
                    .unwrap_or_default();
                Ok(Value::String(Rc::new(val)))
            }
            _ => Err("gui.widget_get_str_prop expects (int, string)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_set_int_prop", move |_vm, args| match args {
            [Value::Int(id), Value::String(key), Value::Int(value)] => {
                validate_str_len(key, "Property key")?;
                let mut gui = state.borrow_mut();
                let w = gui.widget_mut(*id)?;
                let present = w.int_props.contains_key(key.as_str());
                w.check_prop_capacity(present)?;
                w.int_props.insert((**key).clone(), *value);
                Ok(Value::Null)
            }
            _ => Err("gui.widget_set_int_prop expects (int, string, int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_get_int_prop", move |_vm, args| match args {
            [Value::Int(id), Value::String(key)] => {
                let val = state
                    .borrow()
                    .widget(*id)?
                    .int_props
                    .get(key.as_str())
                    .copied()
                    .unwrap_or(0);
                Ok(Value::Int(val))
            }
            _ => Err("gui.widget_get_int_prop expects (int, string)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_set_float_prop", move |_vm, args| match args {
            [Value::Int(id), Value::String(key), Value::Float(value)] => {
                validate_str_len(key, "Property key")?;
                let mut gui = state.borrow_mut();
                let w = gui.widget_mut(*id)?;
                let present = w.float_props.contains_key(key.as_str());
                w.check_prop_capacity(present)?;
                w.float_props.insert((**key).clone(), *value);
                Ok(Value::Null)
            }
            _ => Err("gui.widget_set_float_prop expects (int, string, float)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_get_float_prop", move |_vm, args| match args {
            [Value::Int(id), Value::String(key)] => {
                let val = state
                    .borrow()
                    .widget(*id)?
                    .float_props
                    .get(key.as_str())
                    .copied()
                    .unwrap_or(0.0);
                Ok(Value::Float(val))
            }
            _ => Err("gui.widget_get_float_prop expects (int, string)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_set_bool_prop", move |_vm, args| match args {
            [Value::Int(id), Value::String(key), Value::Bool(value)] => {
                validate_str_len(key, "Property key")?;
                let mut gui = state.borrow_mut();
                let w = gui.widget_mut(*id)?;
                let present = w.bool_props.contains_key(key.as_str());
                w.check_prop_capacity(present)?;
                w.bool_props.insert((**key).clone(), *value);
                Ok(Value::Null)
            }
            _ => Err("gui.widget_set_bool_prop expects (int, string, bool)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_get_bool_prop", move |_vm, args| match args {
            [Value::Int(id), Value::String(key)] => {
                let val = state
                    .borrow()
                    .widget(*id)?
                    .bool_props
                    .get(key.as_str())
                    .copied()
                    .unwrap_or(false);
                Ok(Value::Bool(val))
            }
            _ => Err("gui.widget_get_bool_prop expects (int, string)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_set_style", move |_vm, args| match args {
            [Value::Int(id), Value::String(key), Value::String(value)] => {
                validate_str_len(key, "Style key")?;
                validate_str_len(value, "Style value")?;
                let mut gui = state.borrow_mut();
                let w = gui.widget_mut(*id)?;
                let present = w.styles.contains_key(key.as_str());
                w.check_prop_capacity(present)?;
                w.styles.insert((**key).clone(), (**value).clone());
                Ok(Value::Null)
            }
            _ => Err("gui.widget_set_style expects (int, string, string)".to_string()),
        });
    }
}

fn register_widget_event_fns(state: &Rc<RefCell<PlaygroundGuiState>>, vm: &mut VM) {
    let bindings = [
        ("gui.widget_on_event", EventSignature::Void),
        ("gui.widget_on_str_event", EventSignature::Str),
        ("gui.widget_on_bool_event", EventSignature::Bool),
        ("gui.widget_on_float_event", EventSignature::Float),
    ];

    for (host_name, signature) in bindings {
        let state = Rc::clone(state);
        let expected = format!("{host_name} expects (int, string, fn)");
        vm.register_host_fn(host_name, move |_vm, args| match args {
            [Value::Int(id), Value::String(event), handler] => {
                validate_str_len(event, "Event name")?;
                let mut gui = state.borrow_mut();
                let w = gui.widget_mut(*id)?;
                if !w.events.contains_key(event.as_str()) && w.events.len() >= MAX_EVENTS_PER_WIDGET
                {
                    return Err(format!(
                        "Widget event limit exceeded (maximum {MAX_EVENTS_PER_WIDGET} handlers per widget)"
                    ));
                }
                w.events.insert(
                    (**event).clone(),
                    EventHandler {
                        signature,
                        callback: handler.clone(),
                    },
                );
                Ok(Value::Null)
            }
            _ => Err(expected.clone()),
        });
    }

    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_focus", move |_vm, args| match args {
            [Value::Int(id)] => {
                let mut gui = state.borrow_mut();
                let _ = gui.widget(*id)?;
                gui.focused_widget = Some(*id);
                Ok(Value::Null)
            }
            _ => Err("gui.widget_focus expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.widget_blur", move |_vm, args| match args {
            [Value::Int(id)] => {
                let mut gui = state.borrow_mut();
                let _ = gui.widget(*id)?;
                if gui.focused_widget == Some(*id) {
                    gui.focused_widget = None;
                }
                Ok(Value::Null)
            }
            _ => Err("gui.widget_blur expects (int)".to_string()),
        });
    }
}

/// Helper for tests: find a widget handle by its logical `id` string property.
#[cfg(test)]
fn find_widget_by_id_prop<'a>(
    snapshot: &'a UiSnapshot,
    id_prop: &str,
) -> Option<&'a UiWidgetSnapshot> {
    snapshot
        .widgets
        .values()
        .find(|w| w.str_props.get("id").is_some_and(|v| v == id_prop))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("canonicalize repo root")
    }

    #[test]
    fn counter_example_interactive_clicks_and_reset() {
        let counter_path = repo_root().join("examples/counter.liui");
        let source = std::fs::read_to_string(&counter_path).expect("read examples/counter.liui");

        let (mut session, start) = UiSession::start(&source).expect("counter.liui should start");
        assert!(start.bytecode_size > 0);
        assert!(start.snapshot.running);
        assert!(!start.snapshot.quit_requested);
        assert_eq!(start.snapshot.windows.len(), 1);
        assert_eq!(start.snapshot.windows[0].title, "Lira Counter");
        assert!(start.snapshot.windows[0].visible);

        let count_lbl =
            find_widget_by_id_prop(&start.snapshot, "count_label").expect("count_label");
        assert_eq!(
            count_lbl.str_props.get("text").map(String::as_str),
            Some("Count: 0")
        );
        let status_lbl =
            find_widget_by_id_prop(&start.snapshot, "status_label").expect("status_label");
        assert_eq!(
            status_lbl.str_props.get("text").map(String::as_str),
            Some("At zero")
        );

        let inc_btn = find_widget_by_id_prop(&start.snapshot, "inc_btn").expect("inc_btn");
        assert!(inc_btn.events.contains(&"click".to_string()));
        let reset_btn = find_widget_by_id_prop(&start.snapshot, "reset_btn").expect("reset_btn");

        // Click '+' -> Count: 1 + Positive badge.
        let after_inc = session
            .dispatch_event(inc_btn.id, "click", None)
            .expect("inc click succeeds");
        assert_eq!(
            find_widget_by_id_prop(&after_inc.snapshot, "count_label")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Count: 1")
        );
        assert_eq!(
            find_widget_by_id_prop(&after_inc.snapshot, "status_label")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Positive (+1)")
        );

        // Click 'Reset' -> Count: 0 + At zero badge.
        let after_reset = session
            .dispatch_event(reset_btn.id, "click", None)
            .expect("reset click succeeds");
        assert_eq!(
            find_widget_by_id_prop(&after_reset.snapshot, "count_label")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Count: 0")
        );
        assert_eq!(
            find_widget_by_id_prop(&after_reset.snapshot, "status_label")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("At zero")
        );
    }

    #[test]
    fn two_way_textfield_checkbox_slider_update_reactive_labels() {
        let source = r#"
script {
    @reactive
    class FormState {
        pub var name: string
        pub var agreed: bool
        pub var level: float
    }

    let state = FormState {
        name: "World",
        agreed: false,
        level: 25.0
    }
}

Window {
    title: "Form Controls"
    width: 420
    height: 300

    VBox {
        TextField {
            id: "name_input"
            value: <=> state.name | trim
            placeholder: "Enter name"
            onSubmit: || println("submitted:" + state.name)
        }
        Label {
            id: "greeting"
            text: ${"Hello, " + state.name}
        }
        Checkbox {
            id: "agree_box"
            label: "Accept terms"
            checked: <=> state.agreed
        }
        Label {
            id: "agree_status"
            text: ${"Agreed: " + state.agreed}
        }
        Slider {
            id: "level_slider"
            min: 0.0
            max: 100.0
            value: <=> state.level | clamp(0.0, 100.0)
        }
        Label {
            id: "level_status"
            text: ${"Level: " + state.level}
        }
    }
}
"#;

        let (mut session, start) = UiSession::start(source).expect("form should start");
        let name_id = find_widget_by_id_prop(&start.snapshot, "name_input")
            .expect("name_input")
            .id;
        let agree_id = find_widget_by_id_prop(&start.snapshot, "agree_box")
            .expect("agree_box")
            .id;
        let slider_id = find_widget_by_id_prop(&start.snapshot, "level_slider")
            .expect("level_slider")
            .id;

        // TextField two-way change with trim modifier.
        let r1 = session
            .dispatch_event(
                name_id,
                "change",
                Some(UiEventPayload::Str {
                    value: "  Ada  ".to_string(),
                }),
            )
            .expect("text change");
        assert_eq!(
            find_widget_by_id_prop(&r1.snapshot, "greeting")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Hello, Ada")
        );
        assert_eq!(
            find_widget_by_id_prop(&r1.snapshot, "name_input")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Ada")
        );

        // TextField submit captures println output.
        let r_submit = session
            .dispatch_event(name_id, "submit", None)
            .expect("submit");
        assert_eq!(r_submit.output, vec!["submitted:Ada"]);

        // Checkbox change updates reactive label.
        let r2 = session
            .dispatch_event(
                agree_id,
                "change",
                Some(UiEventPayload::Bool { value: true }),
            )
            .expect("checkbox toggle");
        assert_eq!(
            find_widget_by_id_prop(&r2.snapshot, "agree_status")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Agreed: true")
        );
        assert_eq!(
            find_widget_by_id_prop(&r2.snapshot, "agree_box")
                .and_then(|w| w.bool_props.get("checked"))
                .copied(),
            Some(true)
        );

        // Slider change with clamp modifier updates reactive label and clamps prop.
        let r3 = session
            .dispatch_event(
                slider_id,
                "input",
                Some(UiEventPayload::Float { value: 150.0 }),
            )
            .expect("slider slide");
        assert_eq!(
            find_widget_by_id_prop(&r3.snapshot, "level_status")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Level: 100")
        );
        assert_eq!(
            find_widget_by_id_prop(&r3.snapshot, "level_slider")
                .and_then(|w| w.float_props.get("value"))
                .copied(),
            Some(100.0)
        );
    }

    #[test]
    fn invalid_liui_syntax_returns_compile_error_with_line_and_column() {
        let bad = "Window {\n    Label { text: }\n}\n";
        let err = match UiSession::start(bad) {
            Err(UiStartError::Compile(errors)) => errors,
            other => panic!("expected Compile error, got {other:?}"),
        };
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].line, Some(2));
        assert_eq!(err[0].column, Some(19));

        let check_err = check_ui_source(bad).expect_err("check_ui_source must reject bad syntax");
        assert_eq!(check_err[0].line, Some(2));
        assert_eq!(check_err[0].column, Some(19));
    }

    #[test]
    fn runtime_error_in_event_handler_preserves_live_session_for_subsequent_events() {
        let source = r#"
script {
    @reactive
    class State {
        pub var count: int
    }
    let state = State { count: 0 }

    fn boom() {
        let zero = 0
        println(10 / zero)
    }
}

Window {
    title: "Resilient"
    VBox {
        Label { id: "lbl", text: ${"Count: " + state.count} }
        Button { id: "fail_btn", text: "Fail", onClick: boom }
        Button { id: "ok_btn", text: "Inc", onClick: || state.count += 1 }
    }
}
"#;

        let (mut session, start) = UiSession::start(source).expect("session starts");
        let fail_id = find_widget_by_id_prop(&start.snapshot, "fail_btn")
            .expect("fail_btn")
            .id;
        let ok_id = find_widget_by_id_prop(&start.snapshot, "ok_btn")
            .expect("ok_btn")
            .id;

        // First trigger a runtime error inside an event handler.
        let err = session
            .dispatch_event(fail_id, "click", None)
            .expect_err("division by zero must fail");
        assert!(
            err.error.message.to_lowercase().contains("zero")
                || err.error.message.to_lowercase().contains("division"),
            "unexpected runtime error message: {}",
            err.error.message
        );

        // Subsequent events on the same live session must still succeed!
        let ok = session
            .dispatch_event(ok_id, "click", None)
            .expect("subsequent event must still work");
        assert_eq!(
            find_widget_by_id_prop(&ok.snapshot, "lbl")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Count: 1")
        );
    }

    #[test]
    fn widget_limit_rejects_runaway_widget_creation() {
        let source = r#"
script {
    fn spawn_many() {
        var i = 0
        while i < 600 {
            let _ = label("spam")
            i += 1
        }
    }
}

Window {
    title: "Runaway"
    VBox {
        Button { id: "spam_btn", text: "Spam", onClick: spawn_many }
    }
}
"#;

        let (mut session, start) = UiSession::start(source).expect("initial window starts");
        let spam_id = find_widget_by_id_prop(&start.snapshot, "spam_btn")
            .expect("spam_btn")
            .id;

        let err = session
            .dispatch_event(spam_id, "click", None)
            .expect_err("creating 600 widgets must hit MAX_WIDGETS");
        assert!(
            err.error.message.contains("Widget limit exceeded"),
            "expected widget limit error, got: {}",
            err.error.message
        );
    }

    #[test]
    fn sandbox_and_instruction_budget_guard_ui_handlers() {
        let sandbox_src = r#"
script {
    fn try_fs() {
        println(file_exists("/tmp"))
    }
}
Window {
    title: "Sandbox"
    Button { id: "fs_btn", text: "Probe FS", onClick: try_fs }
}
"#;
        let (mut session, start) = UiSession::start(sandbox_src).expect("starts");
        let fs_id = find_widget_by_id_prop(&start.snapshot, "fs_btn")
            .expect("fs_btn")
            .id;
        let err = session
            .dispatch_event(fs_id, "click", None)
            .expect_err("sandbox must block file_exists");
        assert!(
            err.error.message.contains("sandbox"),
            "expected sandbox error, got: {}",
            err.error.message
        );

        let loop_src = r#"
script {
    @reactive
    class S { pub var n: int }
    let s = S { n: 0 }

    fn hang() {
        while true {}
    }
}
Window {
    title: "Watchdog"
    VBox {
        Label { id: "lbl", text: ${"N=" + s.n} }
        Button { id: "hang_btn", text: "Hang", onClick: hang }
        Button { id: "inc_btn", text: "Inc", onClick: || s.n += 1 }
    }
}
"#;
        let (mut loop_session, start) =
            UiSession::start_with_limits(loop_src, 50_000, Duration::from_secs(2)).expect("starts");
        let hang_id = find_widget_by_id_prop(&start.snapshot, "hang_btn")
            .expect("hang_btn")
            .id;
        let inc_id = find_widget_by_id_prop(&start.snapshot, "inc_btn")
            .expect("inc_btn")
            .id;

        let err = loop_session
            .dispatch_event(hang_id, "click", None)
            .expect_err("infinite loop must trip execution budget");
        assert!(
            err.error.message.contains("instruction limit")
                || err.error.message.contains("timed out"),
            "unexpected watchdog error: {}",
            err.error.message
        );

        // Session recovers after hitting instruction limit!
        let ok = loop_session
            .dispatch_event(inc_id, "click", None)
            .expect("session stays usable after watchdog trip");
        assert_eq!(
            find_widget_by_id_prop(&ok.snapshot, "lbl")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("N=1")
        );
    }

    #[test]
    fn window_close_and_resize_events_invoke_callbacks() {
        let source = r#"
Window {
    title: "Window Events"
    width: 320
    height: 200
    onResize: |w, h| println("resized:" + w + "x" + h)
    onClose: || println("window_closed")

    Label { text: "Hello" }
}
"#;
        let (mut session, start) = UiSession::start(source).expect("starts");
        let win_id = start.snapshot.windows[0].id;

        let resized = session
            .dispatch_event(
                win_id,
                "resize",
                Some(UiEventPayload::Resize {
                    width: 640,
                    height: 480,
                }),
            )
            .expect("resize succeeds");
        assert_eq!(resized.output, vec!["resized:640x480"]);
        assert_eq!(resized.snapshot.windows[0].width, 640);
        assert_eq!(resized.snapshot.windows[0].height, 480);

        let closed = session
            .dispatch_event(win_id, "close", None)
            .expect("close succeeds");
        assert_eq!(closed.output, vec!["window_closed"]);
        assert!(!closed.snapshot.windows[0].visible);
        assert!(!closed.snapshot.running);
    }

    #[test]
    fn stdlib_sandbox_blocks_non_stdlib_imports() {
        let source = r#"
import secret_file

Window {
    title: "Escape"
    Label { text: "No" }
}
"#;
        let err = check_ui_source(source).expect_err("non-stdlib import must fail");
        assert!(
            err.iter().any(|e| e.message.contains("Module not found")),
            "expected Module not found, got: {err:?}"
        );
    }

    #[test]
    fn frontend_liui_samples_compile_and_interact_end_to_end() {
        let samples_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../frontend/samples");

        // 1. ui-counter.liui
        let counter_src =
            std::fs::read_to_string(samples_dir.join("ui-counter.liui")).expect("read ui-counter");
        let (mut counter, start) = UiSession::start(&counter_src).expect("ui-counter starts");
        let inc_id = find_widget_by_id_prop(&start.snapshot, "inc_btn")
            .expect("inc_btn")
            .id;
        let dec_id = find_widget_by_id_prop(&start.snapshot, "dec_btn")
            .expect("dec_btn")
            .id;
        let reset_id = find_widget_by_id_prop(&start.snapshot, "reset_btn")
            .expect("reset_btn")
            .id;

        let s1 = counter
            .dispatch_event(inc_id, "click", None)
            .expect("inc click");
        assert_eq!(
            find_widget_by_id_prop(&s1.snapshot, "count_label")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Count: 1")
        );
        let s2 = counter
            .dispatch_event(reset_id, "click", None)
            .expect("reset click");
        let s3 = counter
            .dispatch_event(dec_id, "click", None)
            .expect("dec click");
        assert_eq!(
            find_widget_by_id_prop(&s2.snapshot, "status_label")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("At zero")
        );
        assert_eq!(
            find_widget_by_id_prop(&s3.snapshot, "status_label")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Negative (-1)")
        );

        // 2. ui-controls.liui
        let controls_src = std::fs::read_to_string(samples_dir.join("ui-controls.liui"))
            .expect("read ui-controls");
        let (mut controls, start) = UiSession::start(&controls_src).expect("ui-controls starts");
        let input_id = find_widget_by_id_prop(&start.snapshot, "name_input")
            .expect("name_input")
            .id;
        let toggle_id = find_widget_by_id_prop(&start.snapshot, "notify_toggle")
            .expect("notify_toggle")
            .id;
        let slider_id = find_widget_by_id_prop(&start.snapshot, "progress_slider")
            .expect("progress_slider")
            .id;

        let r1 = controls
            .dispatch_event(
                input_id,
                "change",
                Some(UiEventPayload::Str {
                    value: "  Helge  ".to_string(),
                }),
            )
            .expect("name change");
        assert_eq!(
            find_widget_by_id_prop(&r1.snapshot, "greeting_label")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Hello, Helge!")
        );

        let r2 = controls
            .dispatch_event(
                toggle_id,
                "change",
                Some(UiEventPayload::Bool { value: false }),
            )
            .expect("toggle off");
        assert_eq!(
            find_widget_by_id_prop(&r2.snapshot, "notify_status")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Notifications are muted")
        );

        let r3 = controls
            .dispatch_event(
                slider_id,
                "change",
                Some(UiEventPayload::Float { value: 100.0 }),
            )
            .expect("slide to 100");
        assert_eq!(
            find_widget_by_id_prop(&r3.snapshot, "done_badge")
                .and_then(|w| w.str_props.get("text"))
                .map(String::as_str),
            Some("Ready to ship!")
        );
        assert_eq!(
            find_widget_by_id_prop(&r3.snapshot, "progress_bar")
                .and_then(|w| w.float_props.get("value"))
                .copied(),
            Some(100.0)
        );
    }
}

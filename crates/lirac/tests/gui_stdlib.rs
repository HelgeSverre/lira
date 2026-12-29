//! End-to-end integration tests for the backend-agnostic `stdlib/gui/` modules
//! (`gui.core`, `gui.widgets`, `gui.events`) backed by `@host("gui.*") extern fn`
//! FFI and `liravm::VM` re-entrant callback dispatch.

use liravm::{Value, VM};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::rc::Rc;

// ============================================================================
// Headless Mock GUI Host
// ============================================================================

#[derive(Debug, Clone)]
struct AppRecord {
    name: String,
    icon: Option<String>,
    run_count: usize,
    quit_count: usize,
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
    destroyed: bool,
    children: Vec<i64>,
    str_props: HashMap<String, String>,
    int_props: HashMap<String, i64>,
    float_props: HashMap<String, f64>,
    bool_props: HashMap<String, bool>,
    styles: HashMap<String, String>,
    events: HashMap<String, Value>,
}

impl WidgetRecord {
    fn new(kind: String) -> Self {
        let mut bool_props = HashMap::new();
        bool_props.insert("visible".to_string(), true);
        bool_props.insert("enabled".to_string(), true);
        Self {
            kind,
            destroyed: false,
            children: Vec::new(),
            str_props: HashMap::new(),
            int_props: HashMap::new(),
            float_props: HashMap::new(),
            bool_props,
            styles: HashMap::new(),
            events: HashMap::new(),
        }
    }
}

/// Scripted user interaction queued to run re-entrantly inside `gui.app_run`.
#[derive(Debug, Clone)]
enum SimulatedEvent {
    Click {
        widget_id_prop: String,
    },
    ChangeText {
        widget_id_prop: String,
        text: String,
    },
    Submit {
        widget_id_prop: String,
    },
    ToggleCheckbox {
        widget_id_prop: String,
        checked: bool,
    },
    Slide {
        widget_id_prop: String,
        value: f64,
    },
    ResizeWindow {
        win_id: i64,
        width: i64,
        height: i64,
    },
    CloseWindow {
        win_id: i64,
    },
    FocusWidget {
        widget_id_prop: String,
    },
    BlurWidget {
        widget_id_prop: String,
    },
}

#[derive(Debug, Default)]
struct HeadlessGuiState {
    next_app_id: i64,
    next_window_id: i64,
    next_widget_id: i64,
    apps: HashMap<i64, AppRecord>,
    windows: HashMap<i64, WindowRecord>,
    widgets: HashMap<i64, WidgetRecord>,
    focused_widget: Option<i64>,
    script: VecDeque<SimulatedEvent>,
    dispatched_events: Vec<String>,
}

impl HeadlessGuiState {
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
        let widget = self
            .widgets
            .get(&id)
            .ok_or_else(|| format!("Unknown GUI widget handle: {id}"))?;
        if widget.destroyed {
            return Err(format!("GUI widget handle {id} has been destroyed"));
        }
        Ok(widget)
    }

    fn widget_mut(&mut self, id: i64) -> Result<&mut WidgetRecord, String> {
        let widget = self
            .widgets
            .get_mut(&id)
            .ok_or_else(|| format!("Unknown GUI widget handle: {id}"))?;
        if widget.destroyed {
            return Err(format!("GUI widget handle {id} has been destroyed"));
        }
        Ok(widget)
    }

    fn find_widget_by_id_prop(&self, id_prop: &str) -> Result<i64, String> {
        self.widgets
            .iter()
            .find(|(_, w)| {
                !w.destroyed && w.str_props.get("id").is_some_and(|value| value == id_prop)
            })
            .map(|(handle, _)| *handle)
            .ok_or_else(|| format!("No live widget with id='{id_prop}'"))
    }
}

/// Complete in-memory mock GUI backend implementing all 38 `@host("gui.*")`
/// functions across `stdlib/gui/core.li` and `stdlib/gui/widgets.li`.
#[derive(Clone, Default)]
struct HeadlessGuiHost {
    state: Rc<RefCell<HeadlessGuiState>>,
}

impl HeadlessGuiHost {
    fn new() -> Self {
        Self::default()
    }

    fn enqueue(&self, event: SimulatedEvent) {
        self.state.borrow_mut().script.push_back(event);
    }

    fn register_on(&self, vm: &mut VM) {
        self.register_app_host_fns(vm);
        self.register_window_host_fns(vm);
        self.register_widget_lifecycle_host_fns(vm);
        self.register_widget_prop_host_fns(vm);
        self.register_widget_event_host_fns(vm);
    }

    fn register_app_host_fns(&self, vm: &mut VM) {
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.app_new", move |_vm, args| match args {
                [Value::String(name)] => {
                    let mut gui = state.borrow_mut();
                    gui.next_app_id += 1;
                    let id = gui.next_app_id;
                    gui.apps.insert(
                        id,
                        AppRecord {
                            name: (**name).clone(),
                            icon: None,
                            run_count: 0,
                            quit_count: 0,
                            running: false,
                        },
                    );
                    Ok(Value::Int(id))
                }
                _ => Err("gui.app_new expects (string)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.app_set_icon", move |_vm, args| match args {
                [Value::Int(app_id), Value::String(path)] => {
                    let mut gui = state.borrow_mut();
                    gui.app_mut(*app_id)?.icon = Some((**path).clone());
                    Ok(Value::Null)
                }
                _ => Err("gui.app_set_icon expects (int, string)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.app_run", move |vm, args| match args {
                [Value::Int(app_id)] => {
                    {
                        let mut gui = state.borrow_mut();
                        let app = gui.app_mut(*app_id)?;
                        app.run_count += 1;
                        app.running = true;
                    }

                    // Drain scripted interactions re-entrantly while app stays running.
                    loop {
                        let next_event = {
                            let mut gui = state.borrow_mut();
                            let running = gui.apps.get(app_id).is_some_and(|app| app.running);
                            if !running {
                                None
                            } else {
                                gui.script.pop_front()
                            }
                        };

                        let Some(event) = next_event else {
                            break;
                        };
                        dispatch_event(&state, vm, event)?;
                    }

                    let mut gui = state.borrow_mut();
                    if let Some(app) = gui.apps.get_mut(app_id) {
                        app.running = false;
                    }
                    Ok(Value::Null)
                }
                _ => Err("gui.app_run expects (int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.app_quit", move |_vm, args| match args {
                [Value::Int(app_id)] => {
                    let mut gui = state.borrow_mut();
                    let app = gui.app_mut(*app_id)?;
                    app.quit_count += 1;
                    app.running = false;
                    Ok(Value::Null)
                }
                _ => Err("gui.app_quit expects (int)".to_string()),
            });
        }
    }

    fn register_window_host_fns(&self, vm: &mut VM) {
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_new", move |_vm, args| match args {
                [Value::String(title), Value::Int(width), Value::Int(height)] => {
                    let mut gui = state.borrow_mut();
                    gui.next_window_id += 1;
                    let id = gui.next_window_id;
                    gui.windows.insert(
                        id,
                        WindowRecord {
                            title: (**title).clone(),
                            width: *width,
                            height: *height,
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
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_set_title", move |_vm, args| match args {
                [Value::Int(win_id), Value::String(title)] => {
                    state.borrow_mut().window_mut(*win_id)?.title = (**title).clone();
                    Ok(Value::Null)
                }
                _ => Err("gui.window_set_title expects (int, string)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_get_title", move |_vm, args| match args {
                [Value::Int(win_id)] => {
                    let title = state.borrow().window(*win_id)?.title.clone();
                    Ok(Value::String(Rc::new(title)))
                }
                _ => Err("gui.window_get_title expects (int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_set_size", move |_vm, args| match args {
                [Value::Int(win_id), Value::Int(width), Value::Int(height)] => {
                    let mut gui = state.borrow_mut();
                    let win = gui.window_mut(*win_id)?;
                    win.width = *width;
                    win.height = *height;
                    Ok(Value::Null)
                }
                _ => Err("gui.window_set_size expects (int, int, int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_get_width", move |_vm, args| match args {
                [Value::Int(win_id)] => Ok(Value::Int(state.borrow().window(*win_id)?.width)),
                _ => Err("gui.window_get_width expects (int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_get_height", move |_vm, args| match args {
                [Value::Int(win_id)] => Ok(Value::Int(state.borrow().window(*win_id)?.height)),
                _ => Err("gui.window_get_height expects (int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_set_position", move |_vm, args| match args {
                [Value::Int(win_id), Value::Int(x), Value::Int(y)] => {
                    state.borrow_mut().window_mut(*win_id)?.position = (*x, *y);
                    Ok(Value::Null)
                }
                _ => Err("gui.window_set_position expects (int, int, int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_show", move |_vm, args| match args {
                [Value::Int(win_id)] => {
                    state.borrow_mut().window_mut(*win_id)?.visible = true;
                    Ok(Value::Null)
                }
                _ => Err("gui.window_show expects (int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_hide", move |_vm, args| match args {
                [Value::Int(win_id)] => {
                    state.borrow_mut().window_mut(*win_id)?.visible = false;
                    Ok(Value::Null)
                }
                _ => Err("gui.window_hide expects (int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_close", move |_vm, args| match args {
                [Value::Int(win_id)] => {
                    let mut gui = state.borrow_mut();
                    let win = gui.window_mut(*win_id)?;
                    win.visible = false;
                    win.closed = true;
                    Ok(Value::Null)
                }
                _ => Err("gui.window_close expects (int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_is_visible", move |_vm, args| match args {
                [Value::Int(win_id)] => Ok(Value::Bool(state.borrow().window(*win_id)?.visible)),
                _ => Err("gui.window_is_visible expects (int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_set_content", move |_vm, args| match args {
                [Value::Int(win_id), Value::Int(widget_id)] => {
                    let mut gui = state.borrow_mut();
                    let _ = gui.widget(*widget_id)?;
                    gui.window_mut(*win_id)?.content = Some(*widget_id);
                    Ok(Value::Null)
                }
                _ => Err("gui.window_set_content expects (int, int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_on_close", move |_vm, args| match args {
                [Value::Int(win_id), handler] => {
                    state.borrow_mut().window_mut(*win_id)?.on_close = Some(handler.clone());
                    Ok(Value::Null)
                }
                _ => Err("gui.window_on_close expects (int, fn)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.window_on_resize", move |_vm, args| match args {
                [Value::Int(win_id), handler] => {
                    state.borrow_mut().window_mut(*win_id)?.on_resize = Some(handler.clone());
                    Ok(Value::Null)
                }
                _ => Err("gui.window_on_resize expects (int, fn)".to_string()),
            });
        }
    }

    fn register_widget_lifecycle_host_fns(&self, vm: &mut VM) {
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_create", move |_vm, args| match args {
                [Value::String(kind)] => {
                    let mut gui = state.borrow_mut();
                    gui.next_widget_id += 1;
                    let id = gui.next_widget_id;
                    gui.widgets.insert(id, WidgetRecord::new((**kind).clone()));
                    Ok(Value::Int(id))
                }
                _ => Err("gui.widget_create expects (string)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_destroy", move |_vm, args| match args {
                [Value::Int(id)] => {
                    let mut gui = state.borrow_mut();
                    gui.widget_mut(*id)?.destroyed = true;
                    if gui.focused_widget == Some(*id) {
                        gui.focused_widget = None;
                    }
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_destroy expects (int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_add_child", move |_vm, args| match args {
                [Value::Int(parent_id), Value::Int(child_id)] => {
                    let mut gui = state.borrow_mut();
                    let _ = gui.widget(*child_id)?;
                    gui.widget_mut(*parent_id)?.children.push(*child_id);
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_add_child expects (int, int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_remove_child", move |_vm, args| match args {
                [Value::Int(parent_id), Value::Int(child_id)] => {
                    let mut gui = state.borrow_mut();
                    gui.widget_mut(*parent_id)?
                        .children
                        .retain(|id| id != child_id);
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_remove_child expects (int, int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_clear_children", move |_vm, args| match args {
                [Value::Int(parent_id)] => {
                    state.borrow_mut().widget_mut(*parent_id)?.children.clear();
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_clear_children expects (int)".to_string()),
            });
        }
    }

    fn register_widget_prop_host_fns(&self, vm: &mut VM) {
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_set_str_prop", move |_vm, args| match args {
                [Value::Int(id), Value::String(key), Value::String(value)] => {
                    state
                        .borrow_mut()
                        .widget_mut(*id)?
                        .str_props
                        .insert((**key).clone(), (**value).clone());
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_set_str_prop expects (int, string, string)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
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
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_set_int_prop", move |_vm, args| match args {
                [Value::Int(id), Value::String(key), Value::Int(value)] => {
                    state
                        .borrow_mut()
                        .widget_mut(*id)?
                        .int_props
                        .insert((**key).clone(), *value);
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_set_int_prop expects (int, string, int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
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
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_set_float_prop", move |_vm, args| match args {
                [Value::Int(id), Value::String(key), Value::Float(value)] => {
                    state
                        .borrow_mut()
                        .widget_mut(*id)?
                        .float_props
                        .insert((**key).clone(), *value);
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_set_float_prop expects (int, string, float)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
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
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_set_bool_prop", move |_vm, args| match args {
                [Value::Int(id), Value::String(key), Value::Bool(value)] => {
                    state
                        .borrow_mut()
                        .widget_mut(*id)?
                        .bool_props
                        .insert((**key).clone(), *value);
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_set_bool_prop expects (int, string, bool)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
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
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_set_style", move |_vm, args| match args {
                [Value::Int(id), Value::String(key), Value::String(value)] => {
                    state
                        .borrow_mut()
                        .widget_mut(*id)?
                        .styles
                        .insert((**key).clone(), (**value).clone());
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_set_style expects (int, string, string)".to_string()),
            });
        }
    }

    fn register_widget_event_host_fns(&self, vm: &mut VM) {
        for host_name in [
            "gui.widget_on_event",
            "gui.widget_on_str_event",
            "gui.widget_on_bool_event",
            "gui.widget_on_float_event",
        ] {
            let state = Rc::clone(&self.state);
            let expected = format!("{host_name} expects (int, string, fn)");
            vm.register_host_fn(host_name, move |_vm, args| match args {
                [Value::Int(id), Value::String(event), handler] => {
                    state
                        .borrow_mut()
                        .widget_mut(*id)?
                        .events
                        .insert((**event).clone(), handler.clone());
                    Ok(Value::Null)
                }
                _ => Err(expected.clone()),
            });
        }
        {
            let state = Rc::clone(&self.state);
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
            let state = Rc::clone(&self.state);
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

    fn dispatch(&self, vm: &mut VM, event: SimulatedEvent) -> Result<(), String> {
        dispatch_event(&self.state, vm, event)
    }

    fn widget_str_prop(&self, id_prop: &str, key: &str) -> String {
        let gui = self.state.borrow();
        let handle = gui
            .find_widget_by_id_prop(id_prop)
            .unwrap_or_else(|err| panic!("{err}"));
        gui.widgets[&handle]
            .str_props
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    fn widget_float_prop(&self, id_prop: &str, key: &str) -> f64 {
        let gui = self.state.borrow();
        let handle = gui
            .find_widget_by_id_prop(id_prop)
            .unwrap_or_else(|err| panic!("{err}"));
        gui.widgets[&handle]
            .float_props
            .get(key)
            .copied()
            .unwrap_or(0.0)
    }

    fn widget_bool_prop(&self, id_prop: &str, key: &str) -> bool {
        let gui = self.state.borrow();
        let handle = gui
            .find_widget_by_id_prop(id_prop)
            .unwrap_or_else(|err| panic!("{err}"));
        gui.widgets[&handle]
            .bool_props
            .get(key)
            .copied()
            .unwrap_or(false)
    }

    fn widget_style(&self, id_prop: &str, key: &str) -> Option<String> {
        let gui = self.state.borrow();
        let handle = gui
            .find_widget_by_id_prop(id_prop)
            .unwrap_or_else(|err| panic!("{err}"));
        gui.widgets[&handle].styles.get(key).cloned()
    }

    fn widget_children_kinds(&self, id_prop: &str) -> Vec<String> {
        let gui = self.state.borrow();
        let handle = gui
            .find_widget_by_id_prop(id_prop)
            .unwrap_or_else(|err| panic!("{err}"));
        gui.widgets[&handle]
            .children
            .iter()
            .map(|child_id| gui.widgets[child_id].kind.clone())
            .collect()
    }
}

/// Dispatch one simulated user interaction against `state` and re-entrantly
/// invoke any registered Lira closure on `vm`.
///
/// The `RefCell` borrow is always dropped BEFORE calling `vm.call_value` so the
/// Lira handler can freely invoke `gui.*` host functions that borrow `state`.
fn dispatch_event(
    state: &Rc<RefCell<HeadlessGuiState>>,
    vm: &mut VM,
    event: SimulatedEvent,
) -> Result<(), String> {
    match event {
        SimulatedEvent::Click { widget_id_prop } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_widget_by_id_prop(&widget_id_prop)?;
                gui.dispatched_events
                    .push(format!("click:{widget_id_prop}"));
                gui.widget(handle)?.events.get("click").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[])?;
            }
        }
        SimulatedEvent::ChangeText {
            widget_id_prop,
            text,
        } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_widget_by_id_prop(&widget_id_prop)?;
                gui.dispatched_events
                    .push(format!("change:{widget_id_prop}={text}"));
                let widget = gui.widget_mut(handle)?;
                widget.str_props.insert("text".to_string(), text.clone());
                widget.events.get("change").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[Value::String(Rc::new(text))])?;
            }
        }
        SimulatedEvent::Submit { widget_id_prop } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_widget_by_id_prop(&widget_id_prop)?;
                gui.dispatched_events
                    .push(format!("submit:{widget_id_prop}"));
                gui.widget(handle)?.events.get("submit").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[])?;
            }
        }
        SimulatedEvent::ToggleCheckbox {
            widget_id_prop,
            checked,
        } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_widget_by_id_prop(&widget_id_prop)?;
                gui.dispatched_events
                    .push(format!("checkbox:{widget_id_prop}={checked}"));
                let widget = gui.widget_mut(handle)?;
                widget.bool_props.insert("checked".to_string(), checked);
                widget.events.get("change").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[Value::Bool(checked)])?;
            }
        }
        SimulatedEvent::Slide {
            widget_id_prop,
            value,
        } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_widget_by_id_prop(&widget_id_prop)?;
                gui.dispatched_events
                    .push(format!("slide:{widget_id_prop}={value}"));
                let widget = gui.widget_mut(handle)?;
                widget.float_props.insert("value".to_string(), value);
                widget.events.get("change").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[Value::Float(value)])?;
            }
        }
        SimulatedEvent::ResizeWindow {
            win_id,
            width,
            height,
        } => {
            let handler = {
                let mut gui = state.borrow_mut();
                gui.dispatched_events
                    .push(format!("resize:{win_id}:{width}x{height}"));
                let win = gui.window_mut(win_id)?;
                win.width = width;
                win.height = height;
                win.on_resize.clone()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[Value::Int(width), Value::Int(height)])?;
            }
        }
        SimulatedEvent::CloseWindow { win_id } => {
            let handler = {
                let mut gui = state.borrow_mut();
                gui.dispatched_events.push(format!("close:{win_id}"));
                let win = gui.window_mut(win_id)?;
                win.visible = false;
                win.closed = true;
                win.on_close.clone()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[])?;
            }
        }
        SimulatedEvent::FocusWidget { widget_id_prop } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_widget_by_id_prop(&widget_id_prop)?;
                gui.focused_widget = Some(handle);
                gui.dispatched_events
                    .push(format!("focus:{widget_id_prop}"));
                gui.widget(handle)?.events.get("focus").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[])?;
            }
        }
        SimulatedEvent::BlurWidget { widget_id_prop } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_widget_by_id_prop(&widget_id_prop)?;
                if gui.focused_widget == Some(handle) {
                    gui.focused_widget = None;
                }
                gui.dispatched_events.push(format!("blur:{widget_id_prop}"));
                gui.widget(handle)?.events.get("blur").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[])?;
            }
        }
    }
    Ok(())
}

// ============================================================================
// Compilation & VM Helpers
// ============================================================================

fn virtual_source_path(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn compile_gui_program(name: &str, source: &str) -> Vec<u8> {
    let path = virtual_source_path(name);
    lirac::compile_with_imports(&path, source)
        .unwrap_or_else(|err| panic!("failed to compile {name}: {err}"))
}

fn create_test_vm(bytecode: &[u8], host: Option<&HeadlessGuiHost>, fiber_mode: bool) -> VM {
    let mut vm = liravm::create_vm(bytecode).expect("bytecode should load cleanly");
    vm.set_fiber_mode(fiber_mode);
    vm.set_capture_output(true);
    if let Some(host) = host {
        host.register_on(&mut vm);
    }
    vm
}

// ============================================================================
// Tests
// ============================================================================

#[test]
fn counter_app_end_to_end_with_reentrant_app_run_dispatch() {
    let source = r#"
import gui.core
import gui.widgets

class CounterState {
    count: int
    name: string
    submitted: int
    locked: bool
}

let state = CounterState { count: 0, name: "", submitted: 0, locked: false }

let app = App.new("Lira Counter")
app.set_icon("assets/counter.png")

let win = Window.new("Counter", 640, 480)
win.set_position(120, 80)
win.set_size(800, 600)
let (w, h) = win.size()
println("win_init=" + win.title() + ":" + w + "x" + h + ":" + win.is_visible())

let root = vbox()
root.set_id("root")
root.set_padding(16)
root.set_spacing(12)
root.set_align("stretch")
root.set_justify("start")
root.set_style("background", COLOR_WHITE.to_hex())

let count_label = label("Count: 0")
count_label.set_id("count_label")
count_label.set_font_size(24)
count_label.set_color(Color.rgb(15, 23, 42).to_hex())

let controls = hbox()
controls.set_id("controls")
controls.set_spacing(8)

let inc_btn = button("+1")
inc_btn.set_id("inc_btn")
inc_btn.set_variant("primary")

let dec_btn = button("-1")
dec_btn.set_id("dec_btn")

let reset_btn = button("Reset")
reset_btn.set_id("reset_btn")

let quit_btn = button("Quit")
quit_btn.set_id("quit_btn")

let name_input = text_field()
name_input.set_id("name_input")
name_input.set_placeholder("Enter your name")

let greeting_label = label("Hello, Guest")
greeting_label.set_id("greeting_label")

let lock_box = checkbox("Lock counter")
lock_box.set_id("lock_box")

let progress_slider = slider(0.0, 100.0)
progress_slider.set_id("progress_slider")
progress_slider.set_step(5.0)

let bar = progress_bar()
bar.set_id("progress_bar")

inc_btn.on_click(|| {
    if !state.locked {
        state.count = state.count + 1
        count_label.set_text("Count: " + state.count)
    }
})

dec_btn.on_click(|| {
    if !state.locked {
        state.count = state.count - 1
        count_label.set_text("Count: " + state.count)
    }
})

reset_btn.on_click(|| {
    state.count = 0
    count_label.set_text("Count: 0")
})

quit_btn.on_click(|| {
    println("quitting_at=" + state.count)
    app.quit()
})

name_input.on_change(|value: string| {
    state.name = value
    greeting_label.set_text("Hello, " + value)
})

name_input.on_submit(|| {
    state.submitted = state.submitted + 1
    greeting_label.set_text("Submitted: " + state.name + " (#" + state.submitted + ")")
})

name_input.on_focus(|| {
    println("input_focused")
})

name_input.on_blur(|| {
    println("input_blurred")
})

lock_box.on_change(|checked: bool| {
    state.locked = checked
    inc_btn.set_enabled(!checked)
    dec_btn.set_enabled(!checked)
})

progress_slider.on_change(|value: float| {
    bar.set_value(value / 100.0)
})

win.on_resize(|rw: int, rh: int| {
    win.set_title("Counter (" + rw + "x" + rh + ")")
})

win.on_close(|| {
    println("window_closed")
})

controls.add_child(inc_btn)
controls.add_child(dec_btn)
controls.add_child(reset_btn)
controls.add_child(quit_btn)

root.add_child(count_label)
root.add_child(controls)
root.add_child(name_input)
root.add_child(greeting_label)
root.add_child(lock_box)
root.add_child(progress_slider)
root.add_child(bar)

win.set_content_widget(root)
win.show()
win.hide()
let hidden_ok = !win.is_visible()
win.show()
println("win_visible=" + win.is_visible() + ":hidden_ok=" + hidden_ok + ":dims=" + win.width() + "x" + win.height())

app.run()
win.close()
println("after_run=" + state.count + ":" + state.name + ":" + state.submitted + ":" + state.locked + ":closed_vis=" + win.is_visible())
"#;

    let bytecode = compile_gui_program("counter_app.li", source);
    let host = HeadlessGuiHost::new();

    // Queue user interactions to run re-entrantly inside `app.run()`.
    host.enqueue(SimulatedEvent::Click {
        widget_id_prop: "inc_btn".to_string(),
    });
    host.enqueue(SimulatedEvent::Click {
        widget_id_prop: "inc_btn".to_string(),
    });
    host.enqueue(SimulatedEvent::Click {
        widget_id_prop: "dec_btn".to_string(),
    });
    host.enqueue(SimulatedEvent::FocusWidget {
        widget_id_prop: "name_input".to_string(),
    });
    host.enqueue(SimulatedEvent::ChangeText {
        widget_id_prop: "name_input".to_string(),
        text: "Helge".to_string(),
    });
    host.enqueue(SimulatedEvent::Submit {
        widget_id_prop: "name_input".to_string(),
    });
    host.enqueue(SimulatedEvent::BlurWidget {
        widget_id_prop: "name_input".to_string(),
    });
    host.enqueue(SimulatedEvent::ToggleCheckbox {
        widget_id_prop: "lock_box".to_string(),
        checked: true,
    });
    // Click while locked must not increment state.count!
    host.enqueue(SimulatedEvent::Click {
        widget_id_prop: "inc_btn".to_string(),
    });
    host.enqueue(SimulatedEvent::Slide {
        widget_id_prop: "progress_slider".to_string(),
        value: 75.0,
    });
    host.enqueue(SimulatedEvent::ResizeWindow {
        win_id: 1,
        width: 1024,
        height: 768,
    });
    host.enqueue(SimulatedEvent::CloseWindow { win_id: 1 });
    host.enqueue(SimulatedEvent::Click {
        widget_id_prop: "quit_btn".to_string(),
    });
    // Trailing click AFTER quit_btn must NOT run because `app.quit()` stopped the loop.
    host.enqueue(SimulatedEvent::Click {
        widget_id_prop: "reset_btn".to_string(),
    });

    let mut vm = create_test_vm(&bytecode, Some(&host), true);
    assert_eq!(vm.run().expect("Counter GUI app should run cleanly"), 0);

    assert_eq!(
        vm.get_output(),
        &[
            "win_init=Counter:800x600:false",
            "win_visible=true:hidden_ok=true:dims=800x600",
            "input_focused",
            "input_blurred",
            "window_closed",
            "quitting_at=1",
            "after_run=1:Helge:1:true:closed_vis=false",
        ]
    );

    // Verify full host app & window state
    {
        let gui = host.state.borrow();
        let app = &gui.apps[&1];
        assert_eq!(app.name, "Lira Counter");
        assert_eq!(app.icon.as_deref(), Some("assets/counter.png"));
        assert_eq!(app.run_count, 1);
        assert_eq!(app.quit_count, 1);
        assert!(!app.running);

        let win = &gui.windows[&1];
        assert_eq!(win.title, "Counter (1024x768)");
        assert_eq!(win.width, 1024);
        assert_eq!(win.height, 768);
        assert_eq!(win.position, (120, 80));
        assert!(win.closed);
        assert!(!win.visible);
        assert!(win.content.is_some());

        // Trailing reset click stayed unconsumed after app.quit()
        assert_eq!(gui.script.len(), 1);
    }

    // Verify widget tree hierarchy, properties, and styles
    assert_eq!(
        host.widget_children_kinds("root"),
        vec![
            "label",
            "hbox",
            "text_field",
            "label",
            "checkbox",
            "slider",
            "progress_bar",
        ]
    );
    assert_eq!(
        host.widget_children_kinds("controls"),
        vec!["button", "button", "button", "button"]
    );
    assert_eq!(host.widget_str_prop("count_label", "text"), "Count: 1");
    assert_eq!(
        host.widget_str_prop("greeting_label", "text"),
        "Submitted: Helge (#1)"
    );
    assert!(!host.widget_bool_prop("inc_btn", "enabled"));
    assert!(!host.widget_bool_prop("dec_btn", "enabled"));
    assert!(host.widget_bool_prop("lock_box", "checked"));
    assert!((host.widget_float_prop("progress_bar", "value") - 0.75).abs() < 1e-9);
    assert_eq!(
        host.widget_style("root", "background").as_deref(),
        Some("#ffffff")
    );
    assert_eq!(
        host.widget_style("count_label", "color").as_deref(),
        Some("#0f172a")
    );
}

#[test]
fn std_gui_prefix_and_reversed_import_order_both_work() {
    let std_prefixed = r#"
import std.gui.core
import std.gui.widgets
import std.gui.events

let app = new_app("StdPrefixed")
let win = new_window("StdWin", 400, 300)
let root = VBox.new()
root.set_id("root")
let lbl = Label.new("From std.gui")
lbl.set_id("lbl")
root.add_child(lbl)
win.set_content(root.handle())
win.show()
let ev = MouseEvent {
    x: 10,
    y: 20,
    button: MouseButton::Left,
    modifiers: Modifiers.none()
}
println(win.title() + "|" + lbl.text() + "|" + ev.x + "," + ev.y + "|" + ev.modifiers.is_empty())
app.run()
"#;

    let reversed_and_mixed = r#"
import gui.widgets
import std.gui.core
import std.gui.events

let app = App.new("Reversed")
let win = Window.new("RevWin", 320, 240)
let root = vbox()
root.set_id("root")
let lbl = label("From reversed")
lbl.set_id("lbl")
root.add_child(lbl)
win.set_content_widget(root)
win.show()
let ev = TouchEvent {
    id: 1,
    x: 5,
    y: 9,
    phase: TouchPhase::Began
}
println(win.title() + "|" + lbl.text() + "|" + ev.id + ":" + ev.x + "," + ev.y)
app.run()
"#;

    for (name, source, expected_out, expected_text) in [
        (
            "std_gui_prefix.li",
            std_prefixed,
            "StdWin|From std.gui|10,20|true",
            "From std.gui",
        ),
        (
            "reversed_mixed_gui.li",
            reversed_and_mixed,
            "RevWin|From reversed|1:5,9",
            "From reversed",
        ),
    ] {
        let bytecode = compile_gui_program(name, source);
        let host = HeadlessGuiHost::new();
        let mut vm = create_test_vm(&bytecode, Some(&host), true);
        assert_eq!(vm.run().expect("program should run"), 0);
        assert_eq!(vm.get_output(), &[expected_out]);
        assert_eq!(host.widget_str_prop("lbl", "text"), expected_text);
    }
}

#[test]
fn widget_interface_polymorphism_and_all_18_widgets() {
    let source = r##"
import gui.widgets

fn configure_widget(w: Widget, id: string, visible: bool, enabled: bool) -> int {
    w.set_id(id)
    w.set_visible(visible)
    w.set_enabled(enabled)
    return w.handle()
}

fn summarize_widget(w: Widget) -> string {
    return w.id() + ":" + w.visible() + ":" + w.enabled()
}

let root = vbox()
root.set_id("root")
root.set_padding(10)
root.set_spacing(6)

let row = HBox.new()
row.set_spacing(4)
row.set_align("center")
row.set_justify("space-between")

let g = grid(3)
g.set_row_gap(8)
g.set_column_gap(12)
g.set_columns(4)

let sv = scroll_view()
sv.set_direction("vertical")
sv.scroll_to(10, 45)
let (sx, sy) = sv.scroll_position()

let p = panel()
p.set_title("Settings")

let c = card()
c.set_title("Profile")
c.set_elevation(2)

let sp = spacer()
sp.set_size(24)

let div = divider()
div.set_orientation("horizontal")
div.set_thickness(2)

let ov = overlay()
ov.set_alignment("center")

let md = modal()
md.set_title("Confirm")
md.set_open(true)
md.on_close(|| {
    md.set_open(false)
})

let frag = fragment()

let lbl = label("Title")
lbl.set_font_size(18)
lbl.set_color("#112233")

let img = image("logo.png")
img.set_alt("Logo")
img.set_fit("contain")
img.set_source("logo_v2.png")

let pb = progress_bar()
pb.set_min(0.0)
pb.set_max(10.0)
pb.set_value(4.5)
pb.set_indeterminate(true)

let btn = button("Save")
btn.set_variant("primary")

let tf = text_field()
tf.set_placeholder("Type...")
tf.set_text("draft")
tf.set_readonly(true)

let chk = checkbox("Agree")
chk.set_label("I agree")
chk.set_checked(true)

let sld = slider(1.0, 5.0)
sld.set_step(0.5)
sld.set_value(3.5)

// Heterogeneous array of Widget interface values
let all_widgets: [Widget] = [
    row, g, sv, p, c, sp, div, ov, md, frag,
    lbl, img, pb, btn, tf, chk, sld
]

var i = 0
while i < len(all_widgets) {
    let h = configure_widget(all_widgets[i], "w" + i, true, i != 13)
    assert(h > 0)
    root.add_child(all_widgets[i])
    i = i + 1
}

// Focus & blur through Widget interface
all_widgets[14].focus()
all_widgets[14].blur()

// Generic property/style helpers and child removal / clearing on a scratch container
let scratch = VBox.new()
scratch.set_id("scratch")
let temp_a = label("A")
let temp_b = label("B")
scratch.add_child(temp_a)
scratch.add_child_id(temp_b.handle())
scratch.remove_child(temp_a)
scratch.remove_child_id(temp_b.handle())
scratch.add_child(temp_a)
scratch.clear_children()
temp_a.set_str_prop("custom_s", "ok")
temp_a.set_int_prop("custom_i", 99)
temp_a.set_float_prop("custom_f", 2.5)
temp_a.set_bool_prop("custom_b", true)
temp_a.set_width(120)
temp_a.set_height(40)
temp_a.set_opacity(0.8)
println("custom=" + temp_a.get_str_prop("custom_s") + ":" + temp_a.get_int_prop("custom_i") + ":" + temp_a.get_float_prop("custom_f") + ":" + temp_a.get_bool_prop("custom_b"))
temp_b.destroy()

println("count=" + len(all_widgets))
println("grid=" + g.columns() + ":" + g.row_gap() + ":" + g.column_gap())
println("scroll=" + sv.direction() + ":" + sx + "," + sy)
println("panel_card=" + p.title() + "|" + c.title() + ":" + c.elevation())
println("spacer_div=" + sp.size() + "|" + div.orientation() + ":" + div.thickness())
println("overlay_modal=" + ov.alignment() + "|" + md.title() + ":" + md.is_open())
println("display=" + lbl.text() + ":" + lbl.font_size() + "|" + img.source() + ":" + img.alt() + ":" + img.fit() + "|" + pb.value() + ":" + pb.indeterminate())
println("inputs=" + btn.text() + ":" + btn.variant() + "|" + tf.text() + ":" + tf.placeholder() + ":" + tf.readonly() + "|" + chk.label() + ":" + chk.checked() + "|" + sld.min() + ".." + sld.max() + "@" + sld.value())
println("poly_btn=" + summarize_widget(btn))
"##;

    let bytecode = compile_gui_program("all_widgets.li", source);
    let host = HeadlessGuiHost::new();
    let mut vm = create_test_vm(&bytecode, Some(&host), true);
    assert_eq!(vm.run().expect("all 18 widgets program should succeed"), 0);

    assert_eq!(
        vm.get_output(),
        &[
            "custom=ok:99:2.5:true",
            "count=17",
            "grid=4:8:12",
            "scroll=vertical:10,45",
            "panel_card=Settings|Profile:2",
            "spacer_div=24|horizontal:2",
            "overlay_modal=center|Confirm:true",
            "display=Title:18|logo_v2.png:Logo:contain|4.5:true",
            "inputs=Save:primary|draft:Type...:true|I agree:true|1..5@3.5",
            "poly_btn=w13:true:false",
        ]
    );

    assert_eq!(
        host.widget_children_kinds("root"),
        vec![
            "hbox",
            "grid",
            "scroll_view",
            "panel",
            "card",
            "spacer",
            "divider",
            "overlay",
            "modal",
            "fragment",
            "label",
            "image",
            "progress_bar",
            "button",
            "text_field",
            "checkbox",
            "slider",
        ]
    );
    assert!(host.widget_children_kinds("scratch").is_empty());
    assert!(host.state.borrow().focused_widget.is_none());
}

#[test]
fn gui_events_and_color_value_types_execute_without_host_registration() {
    let source = r#"
import gui.events
import gui.core

fn button_name(b: MouseButton) -> string {
    return match b {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    }
}

fn phase_name(p: TouchPhase) -> string {
    return match p {
        TouchPhase::Began => "began",
        TouchPhase::Moved => "moved",
        TouchPhase::Ended => "ended",
        TouchPhase::Cancelled => "cancelled",
    }
}

let mods_empty = modifiers_none()
let mods_ctrl = Modifiers { shift: false, ctrl: true, alt: false, meta: false }
let mouse = MouseEvent { x: 42, y: 84, button: MouseButton::Right, modifiers: mods_ctrl }
let key = KeyEvent { key: "Enter", modifiers: mods_empty, repeat: true }
let touch = TouchEvent { id: 7, x: 100, y: 200, phase: TouchPhase::Moved }

println("mouse=" + mouse.x + "," + mouse.y + ":" + button_name(mouse.button) + ":" + mouse.modifiers.is_empty())
println("key=" + key.key + ":" + key.modifiers.is_empty() + ":" + key.repeat)
println("touch=" + touch.id + ":" + phase_name(touch.phase))

let accent = Color.rgb(0, 122, 255)
let glass = accent.with_alpha(128)
let clamped = color_rgba(-10, 300, 15, 999)
println("hex=" + accent.to_hex() + "|" + glass.to_hex() + "|" + clamped.to_hex())
println("css=" + glass.to_css())
println("consts=" + COLOR_WHITE.to_hex() + "|" + COLOR_BLACK.to_hex() + "|" + COLOR_RED.to_hex() + "|" + COLOR_GREEN.to_hex() + "|" + COLOR_BLUE.to_hex() + "|" + COLOR_TRANSPARENT.to_hex())
"#;

    // Pure value types require ZERO gui.* host registrations to run!
    let bytecode = compile_gui_program("events_and_colors.li", source);
    let mut vm = create_test_vm(&bytecode, None, true);
    assert_eq!(vm.run().expect("pure events & colors should succeed"), 0);
    assert_eq!(
        vm.get_output(),
        &[
            "mouse=42,84:right:false",
            "key=Enter:true:true",
            "touch=7:moved",
            "hex=#007aff|#007aff80|#00ff0f",
            "css=rgba(0, 122, 255, 128)",
            "consts=#ffffff|#000000|#ff0000|#00ff00|#0000ff|#00000000",
        ]
    );
}

#[test]
fn post_run_callback_dispatch_and_bytecode_roundtrip_both_vm_modes() {
    let source = r#"
import gui.core
import gui.widgets

var total = 0
let win = new_window("PostRun", 500, 400)
let root = vbox()
root.set_id("root")

let out = label("0")
out.set_id("out")

let btn = button("Add 10")
btn.set_id("add_btn")
btn.on_click(|| {
    total = total + 10
    out.set_text("" + total)
})

let field = text_field()
field.set_id("field")
field.on_change(|s: string| {
    win.set_title("Typed: " + s)
})

root.add_child(out)
root.add_child(btn)
root.add_child(field)
win.set_content_widget(root)
win.show()
"#;

    let bytecode = compile_gui_program("post_run_roundtrip.li", source);

    for fiber_mode in [false, true] {
        // Reload fresh Program from serialized bytecode on every iteration to
        // prove clean bytecode round-trip.
        let program = liravm::bytecode::load(&bytecode).expect("bytecode round-trip load");
        let host = HeadlessGuiHost::new();
        let mut vm = VM::new(program);
        vm.set_fiber_mode(fiber_mode);
        vm.set_capture_output(true);
        host.register_on(&mut vm);

        assert_eq!(vm.run().expect("setup run succeeds"), 0);
        assert_eq!(host.widget_str_prop("out", "text"), "0");

        // Drive callbacks directly from the host after vm.run() finishes.
        host.dispatch(
            &mut vm,
            SimulatedEvent::Click {
                widget_id_prop: "add_btn".to_string(),
            },
        )
        .expect("first click succeeds");
        host.dispatch(
            &mut vm,
            SimulatedEvent::Click {
                widget_id_prop: "add_btn".to_string(),
            },
        )
        .expect("second click succeeds");
        host.dispatch(
            &mut vm,
            SimulatedEvent::ChangeText {
                widget_id_prop: "field".to_string(),
                text: "Lira GUI".to_string(),
            },
        )
        .expect("text change succeeds");

        assert_eq!(host.widget_str_prop("out", "text"), "20");
        assert_eq!(host.state.borrow().windows[&1].title, "Typed: Lira GUI");
    }
}

#[test]
fn unregistered_gui_host_functions_fail_cleanly() {
    let app_source = r#"
import gui.core
let app = new_app("MissingHost")
"#;
    let app_bytecode = compile_gui_program("missing_app_host.li", app_source);
    let mut vm = create_test_vm(&app_bytecode, None, true);
    let err = vm
        .run()
        .expect_err("calling new_app without registering gui.app_new must fail");
    assert!(
        err.contains("Unregistered host function: 'gui.app_new'"),
        "expected unregistered gui.app_new error, got: {err}"
    );

    let widget_source = r#"
import gui.widgets
let lbl = label("NoHost")
"#;
    let widget_bytecode = compile_gui_program("missing_widget_host.li", widget_source);
    let mut vm = create_test_vm(&widget_bytecode, None, true);
    let err = vm
        .run()
        .expect_err("calling label without registering gui.widget_create must fail");
    assert!(
        err.contains("Unregistered host function: 'gui.widget_create'"),
        "expected unregistered gui.widget_create error, got: {err}"
    );
}

#[test]
fn host_rejects_destroyed_widget_and_checker_rejects_misuse() {
    // 1. Runtime negative case: mutating a destroyed widget returns a clean host error.
    let destroyed_source = r#"
import gui.widgets
let lbl = label("Ephemeral")
lbl.destroy()
lbl.set_text("Too late")
"#;
    let bytecode = compile_gui_program("destroyed_widget.li", destroyed_source);
    let host = HeadlessGuiHost::new();
    let mut vm = create_test_vm(&bytecode, Some(&host), true);
    let err = vm
        .run()
        .expect_err("using a destroyed widget handle must return host error");
    assert!(
        err.contains("has been destroyed"),
        "expected destroyed-widget error, got: {err}"
    );

    // 2. Compile-time negative cases: non-Widget arg & wrong callback signature.
    let bad_child = r#"
import gui.core
import gui.widgets
let root = vbox()
let win = new_window("NotAWidget", 100, 100)
root.add_child(win)
"#;
    let err = lirac::compile_with_imports(&virtual_source_path("bad_child.li"), bad_child)
        .expect_err("passing Window as Widget must fail type checking");
    assert!(
        err.contains("Widget") || err.contains("mismatch"),
        "expected Widget type error, got: {err}"
    );

    let bad_callback = r#"
import gui.widgets
let tf = text_field()
tf.on_change(|n: int| {
    println(n)
})
"#;
    let err = lirac::compile_with_imports(&virtual_source_path("bad_callback.li"), bad_callback)
        .expect_err("passing fn(int) -> void to TextField.on_change must fail type checking");
    assert!(
        err.contains("mismatch") || err.contains("string"),
        "expected callback signature mismatch, got: {err}"
    );
}

#[test]
fn method_interface_argument_boxing_regression() {
    // Regression test for `emit_ordered_method_args` boxing interface-typed
    // arguments across class methods (positional, named, defaulted, static,
    // nested `[Widget]`, and custom struct implementing `Widget`).
    let source = r##"
import gui.core
import gui.widgets

struct CustomWidget {
    raw_id: int

    fn handle(self) -> int { return self.raw_id }
    fn id(self) -> string { return "custom_" + self.raw_id }
    fn set_id(self, id: string) {}
    fn visible(self) -> bool { return true }
    fn set_visible(self, visible: bool) {}
    fn enabled(self) -> bool { return true }
    fn set_enabled(self, enabled: bool) {}
    fn focus(self) {}
    fn blur(self) {}
}

class HostHelper {
    fn inspect_static(w: Widget) -> string {
        return w.id() + "#" + w.handle()
    }

    fn inspect_with_default(self, w: Widget = label("default")) -> string {
        return w.id() + "#" + w.handle()
    }

    fn inspect_optional(self, w: Widget?, fallback: Widget) -> string {
        let chosen: Widget = w ?? fallback
        return chosen.id() + "#" + chosen.handle()
    }

    fn collect_handles(self, widgets: [Widget]) -> string {
        var out = ""
        var i = 0
        while i < len(widgets) {
            if i > 0 {
                out = out + ","
            }
            out = out + widgets[i].handle()
            i = i + 1
        }
        return out
    }
}

let root = vbox()
root.set_id("root")

let lbl = label("Hello")
lbl.set_id("lbl")

let btn = button("Go")
btn.set_id("btn")

let backing = label("Backed")
backing.set_id("backing")
let custom = CustomWidget { raw_id: backing.handle() }

// Positional & named interface arguments on inherited class methods
root.add_child(lbl)
root.add_child(child: btn)
root.add_child(custom)

// Static method, defaulted parameter, optional interface arg, and `[Widget]` method args
let helper = HostHelper {}
println("static=" + HostHelper.inspect_static(lbl))
println("named=" + helper.inspect_with_default(w: custom))
println("default_ok=" + (len(helper.inspect_with_default()) > 0))
println("opt_some=" + helper.inspect_optional(btn, lbl))
println("opt_none=" + helper.inspect_optional(null, custom))
println("fresh_arr=" + helper.collect_handles([lbl]))
let mixed: [Widget] = []
mixed.push(lbl)
mixed.push(btn)
mixed.push(custom)
println("batch=" + helper.collect_handles(mixed))

// Window.set_content_widget accepts concrete container class directly
let win = new_window("Reg", 200, 100)
win.set_content_widget(root)
"##;

    let bytecode = compile_gui_program("method_interface_boxing.li", source);
    let host = HeadlessGuiHost::new();
    let mut vm = create_test_vm(&bytecode, Some(&host), true);
    assert_eq!(vm.run().expect("method interface boxing must succeed"), 0);

    assert_eq!(
        vm.get_output(),
        &[
            "static=lbl#2",
            "named=custom_4#4",
            "default_ok=true",
            "opt_some=btn#3",
            "opt_none=custom_4#4",
            "fresh_arr=2",
            "batch=2,3,4",
        ]
    );
    assert_eq!(
        host.widget_children_kinds("root"),
        vec!["label", "button", "label"]
    );
    assert_eq!(host.state.borrow().windows[&1].content, Some(1));
}

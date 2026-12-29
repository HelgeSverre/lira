//! Shared 38-function headless `gui.*` host and filesystem helpers for
//! `lira-ui` end-to-end integration tests.

#![allow(dead_code)]

use liravm::{Value, VM};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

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
    detached: bool,
    children: Vec<i64>,
    str_props: HashMap<String, String>,
    int_props: HashMap<String, i64>,
    float_props: HashMap<String, f64>,
    bool_props: HashMap<String, bool>,
    styles: HashMap<String, String>,
    events: HashMap<String, Value>,
    /// Exact count of `gui.widget_set_str_prop` calls per property key.
    str_prop_write_counts: HashMap<String, usize>,
}

impl WidgetRecord {
    fn new(kind: String) -> Self {
        let mut bool_props = HashMap::new();
        bool_props.insert("visible".to_string(), true);
        bool_props.insert("enabled".to_string(), true);
        Self {
            kind,
            destroyed: false,
            detached: false,
            children: Vec::new(),
            str_props: HashMap::new(),
            int_props: HashMap::new(),
            float_props: HashMap::new(),
            bool_props,
            styles: HashMap::new(),
            events: HashMap::new(),
            str_prop_write_counts: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum SimulatedEvent {
    Click {
        widget_id: String,
    },
    ChangeText {
        widget_id: String,
        text: String,
    },
    Submit {
        widget_id: String,
    },
    ToggleCheckbox {
        widget_id: String,
        checked: bool,
    },
    Slide {
        widget_id: String,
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
        widget_id: String,
    },
    BlurWidget {
        widget_id: String,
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
        let w = self
            .widgets
            .get(&id)
            .ok_or_else(|| format!("Unknown GUI widget handle: {id}"))?;
        if w.destroyed {
            return Err(format!("GUI widget handle {id} has been destroyed"));
        }
        Ok(w)
    }

    fn widget_mut(&mut self, id: i64) -> Result<&mut WidgetRecord, String> {
        let w = self
            .widgets
            .get_mut(&id)
            .ok_or_else(|| format!("Unknown GUI widget handle: {id}"))?;
        if w.destroyed {
            return Err(format!("GUI widget handle {id} has been destroyed"));
        }
        Ok(w)
    }

    fn mark_detached_recursive(&mut self, id: i64) {
        let children = if let Some(w) = self.widgets.get_mut(&id) {
            w.detached = true;
            w.children.clone()
        } else {
            return;
        };
        for child in children {
            self.mark_detached_recursive(child);
        }
    }

    fn find_mounted_widget_by_id(&self, id_prop: &str) -> Result<i64, String> {
        self.widgets
            .iter()
            .filter(|(_, w)| {
                !w.destroyed && !w.detached && w.str_props.get("id").is_some_and(|v| v == id_prop)
            })
            .max_by_key(|(handle, _)| *handle)
            .map(|(handle, _)| *handle)
            .ok_or_else(|| format!("No mounted widget with id='{id_prop}'"))
    }
}

#[derive(Clone, Default)]
pub struct HeadlessGuiHost {
    state: Rc<RefCell<HeadlessGuiState>>,
}

impl HeadlessGuiHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&self, event: SimulatedEvent) {
        self.state.borrow_mut().script.push_back(event);
    }

    pub fn register_on(&self, vm: &mut VM) {
        self.register_app_fns(vm);
        self.register_window_fns(vm);
        self.register_widget_lifecycle_fns(vm);
        self.register_widget_prop_fns(vm);
        self.register_widget_event_fns(vm);
    }

    fn register_app_fns(&self, vm: &mut VM) {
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
                    state.borrow_mut().app_mut(*app_id)?.icon = Some((**path).clone());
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
                    loop {
                        let next_event = {
                            let mut gui = state.borrow_mut();
                            let running = gui.apps.get(app_id).is_some_and(|a| a.running);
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

    fn register_window_fns(&self, vm: &mut VM) {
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
                [Value::Int(win_id), Value::Int(w), Value::Int(h)] => {
                    let mut gui = state.borrow_mut();
                    let win = gui.window_mut(*win_id)?;
                    win.width = *w;
                    win.height = *h;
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

    fn register_widget_lifecycle_fns(&self, vm: &mut VM) {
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
                    gui.mark_detached_recursive(*child_id);
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_remove_child expects (int, int)".to_string()),
            });
        }
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_clear_children", move |_vm, args| match args {
                [Value::Int(parent_id)] => {
                    let mut gui = state.borrow_mut();
                    let removed = core::mem::take(&mut gui.widget_mut(*parent_id)?.children);
                    for child in removed {
                        gui.mark_detached_recursive(child);
                    }
                    Ok(Value::Null)
                }
                _ => Err("gui.widget_clear_children expects (int)".to_string()),
            });
        }
    }

    fn register_widget_prop_fns(&self, vm: &mut VM) {
        {
            let state = Rc::clone(&self.state);
            vm.register_host_fn("gui.widget_set_str_prop", move |_vm, args| match args {
                [Value::Int(id), Value::String(key), Value::String(value)] => {
                    let mut gui = state.borrow_mut();
                    let w = gui.widget_mut(*id)?;
                    *w.str_prop_write_counts.entry((**key).clone()).or_insert(0) += 1;
                    w.str_props.insert((**key).clone(), (**value).clone());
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

    fn register_widget_event_fns(&self, vm: &mut VM) {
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

    pub fn dispatch(&self, vm: &mut VM, event: SimulatedEvent) -> Result<(), String> {
        dispatch_event(&self.state, vm, event)
    }

    pub fn click(&self, vm: &mut VM, widget_id: &str) {
        self.dispatch(
            vm,
            SimulatedEvent::Click {
                widget_id: widget_id.to_string(),
            },
        )
        .unwrap_or_else(|e| panic!("click({widget_id}) failed: {e}"));
    }

    pub fn change_text(&self, vm: &mut VM, widget_id: &str, text: &str) {
        self.dispatch(
            vm,
            SimulatedEvent::ChangeText {
                widget_id: widget_id.to_string(),
                text: text.to_string(),
            },
        )
        .unwrap_or_else(|e| panic!("change_text({widget_id}) failed: {e}"));
    }

    pub fn toggle_checkbox(&self, vm: &mut VM, widget_id: &str, checked: bool) {
        self.dispatch(
            vm,
            SimulatedEvent::ToggleCheckbox {
                widget_id: widget_id.to_string(),
                checked,
            },
        )
        .unwrap_or_else(|e| panic!("toggle_checkbox({widget_id}) failed: {e}"));
    }

    pub fn slide(&self, vm: &mut VM, widget_id: &str, value: f64) {
        self.dispatch(
            vm,
            SimulatedEvent::Slide {
                widget_id: widget_id.to_string(),
                value,
            },
        )
        .unwrap_or_else(|e| panic!("slide({widget_id}) failed: {e}"));
    }

    pub fn widget_handle(&self, id_prop: &str) -> i64 {
        self.state
            .borrow()
            .find_mounted_widget_by_id(id_prop)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    pub fn widget_str_prop(&self, id_prop: &str, key: &str) -> String {
        let gui = self.state.borrow();
        let handle = gui
            .find_mounted_widget_by_id(id_prop)
            .unwrap_or_else(|e| panic!("{e}"));
        gui.widgets[&handle]
            .str_props
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    pub fn widget_int_prop(&self, id_prop: &str, key: &str) -> i64 {
        let gui = self.state.borrow();
        let handle = gui
            .find_mounted_widget_by_id(id_prop)
            .unwrap_or_else(|e| panic!("{e}"));
        gui.widgets[&handle]
            .int_props
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    pub fn widget_bool_prop(&self, id_prop: &str, key: &str) -> bool {
        let gui = self.state.borrow();
        let handle = gui
            .find_mounted_widget_by_id(id_prop)
            .unwrap_or_else(|e| panic!("{e}"));
        gui.widgets[&handle]
            .bool_props
            .get(key)
            .copied()
            .unwrap_or(false)
    }

    pub fn widget_float_prop(&self, id_prop: &str, key: &str) -> f64 {
        let gui = self.state.borrow();
        let handle = gui
            .find_mounted_widget_by_id(id_prop)
            .unwrap_or_else(|e| panic!("{e}"));
        gui.widgets[&handle]
            .float_props
            .get(key)
            .copied()
            .unwrap_or(0.0)
    }

    pub fn widget_style(&self, id_prop: &str, key: &str) -> Option<String> {
        let gui = self.state.borrow();
        let handle = gui
            .find_mounted_widget_by_id(id_prop)
            .unwrap_or_else(|e| panic!("{e}"));
        gui.widgets[&handle].styles.get(key).cloned()
    }

    pub fn str_prop_write_count_by_handle(&self, handle: i64, key: &str) -> usize {
        self.state.borrow().widgets[&handle]
            .str_prop_write_counts
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    pub fn mounted_texts_under(&self, container_id: &str) -> Vec<String> {
        let gui = self.state.borrow();
        let root = gui
            .find_mounted_widget_by_id(container_id)
            .unwrap_or_else(|e| panic!("{e}"));
        let mut out = Vec::new();
        collect_label_texts(&gui, root, &mut out);
        out
    }

    pub fn app_name(&self, app_id: i64) -> String {
        self.state.borrow().apps[&app_id].name.clone()
    }

    pub fn window_title(&self, win_id: i64) -> String {
        self.state.borrow().windows[&win_id].title.clone()
    }
}

fn collect_label_texts(gui: &HeadlessGuiState, id: i64, out: &mut Vec<String>) {
    let w = &gui.widgets[&id];
    if w.kind == "label" {
        out.push(w.str_props.get("text").cloned().unwrap_or_default());
    }
    for &child in &w.children {
        collect_label_texts(gui, child, out);
    }
}

fn dispatch_event(
    state: &Rc<RefCell<HeadlessGuiState>>,
    vm: &mut VM,
    event: SimulatedEvent,
) -> Result<(), String> {
    match event {
        SimulatedEvent::Click { widget_id } => {
            let handler = {
                let gui = state.borrow();
                let handle = gui.find_mounted_widget_by_id(&widget_id)?;
                gui.widget(handle)?.events.get("click").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[])?;
            }
        }
        SimulatedEvent::ChangeText { widget_id, text } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_mounted_widget_by_id(&widget_id)?;
                let w = gui.widget_mut(handle)?;
                w.str_props.insert("text".to_string(), text.clone());
                w.events.get("change").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[Value::String(Rc::new(text))])?;
            }
        }
        SimulatedEvent::Submit { widget_id } => {
            let handler = {
                let gui = state.borrow();
                let handle = gui.find_mounted_widget_by_id(&widget_id)?;
                gui.widget(handle)?.events.get("submit").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[])?;
            }
        }
        SimulatedEvent::ToggleCheckbox { widget_id, checked } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_mounted_widget_by_id(&widget_id)?;
                let w = gui.widget_mut(handle)?;
                w.bool_props.insert("checked".to_string(), checked);
                w.events.get("change").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[Value::Bool(checked)])?;
            }
        }
        SimulatedEvent::Slide { widget_id, value } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_mounted_widget_by_id(&widget_id)?;
                let w = gui.widget_mut(handle)?;
                w.float_props.insert("value".to_string(), value);
                w.events.get("change").cloned()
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
                let win = gui.window_mut(win_id)?;
                win.visible = false;
                win.closed = true;
                win.on_close.clone()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[])?;
            }
        }
        SimulatedEvent::FocusWidget { widget_id } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_mounted_widget_by_id(&widget_id)?;
                gui.focused_widget = Some(handle);
                gui.widget(handle)?.events.get("focus").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[])?;
            }
        }
        SimulatedEvent::BlurWidget { widget_id } => {
            let handler = {
                let mut gui = state.borrow_mut();
                let handle = gui.find_mounted_widget_by_id(&widget_id)?;
                if gui.focused_widget == Some(handle) {
                    gui.focused_widget = None;
                }
                gui.widget(handle)?.events.get("blur").cloned()
            };
            if let Some(cb) = handler {
                vm.call_value(cb, &[])?;
            }
        }
    }
    Ok(())
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repo root")
}

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = repo_root().join("target").join(format!(
            "tmp_liui_{}_{}_{}",
            label,
            std::process::id(),
            id
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    pub fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.path.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&p, content).expect("write temp file");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

//! Dynamic Host Function Registry
//!
//! Stores host-provided callbacks invoked by bytecode via `Opcode::CallHost`.
//! Designed with `core`/`alloc`-equivalent primitives (`BTreeMap`, `Rc`,
//! `RefCell`) so porting `liravm` to `#![no_std]` + `alloc` requires minimal
//! changes.

use crate::value::Value;
use crate::vm::VM;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt;

/// Stateful (`FnMut`) host callback invoked by `Opcode::CallHost`.
pub type HostCallback = Rc<RefCell<dyn FnMut(&mut VM, &[Value]) -> Result<Value, String>>>;

/// Re-entrant (`Fn`) host callback invoked by `Opcode::CallHost`.
pub type SharedHostCallback = Rc<dyn Fn(&mut VM, &[Value]) -> Result<Value, String>>;

/// A registered host callback entry.
#[derive(Clone)]
pub enum HostFn {
    /// Stateful callback backed by `RefCell`; rejects re-entrant invocation
    /// with a runtime error rather than panicking.
    Mut(HostCallback),
    /// Shared callback that supports re-entrant invocation (for example when
    /// a host function invokes a Lira callback that calls back into the same
    /// host function).
    Shared(SharedHostCallback),
}

impl HostFn {
    /// Invoke this host function with access to the VM and evaluated arguments.
    pub fn invoke(&self, name: &str, vm: &mut VM, args: &[Value]) -> Result<Value, String> {
        match self {
            Self::Mut(cb) => {
                let mut callback = cb.try_borrow_mut().map_err(|_| {
                    format!(
                        "Host function '{}' cannot be invoked re-entrantly; register with register_host_fn_shared instead",
                        name
                    )
                })?;
                callback(vm, args)
            }
            Self::Shared(cb) => cb(vm, args),
        }
    }
}

impl fmt::Debug for HostFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mut(_) => f.write_str("HostFn::Mut(<callback>)"),
            Self::Shared(_) => f.write_str("HostFn::Shared(<callback>)"),
        }
    }
}

/// Registry mapping namespaced host symbols (e.g. `"gui.set_text"`) to Rust
/// callbacks callable from Lira `extern fn` declarations.
#[derive(Clone, Default)]
pub struct HostRegistry {
    functions: BTreeMap<String, HostFn>,
}

impl HostRegistry {
    /// Create an empty host function registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a stateful (`FnMut`) host function under `name`.
    ///
    /// Replaces any previously registered callback with the same name.
    pub fn register<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: FnMut(&mut VM, &[Value]) -> Result<Value, String> + 'static,
    {
        self.functions
            .insert(name.into(), HostFn::Mut(Rc::new(RefCell::new(f))));
    }

    /// Register a re-entrant (`Fn`) host function under `name`.
    ///
    /// Replaces any previously registered callback with the same name.
    pub fn register_shared<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(&mut VM, &[Value]) -> Result<Value, String> + 'static,
    {
        self.functions
            .insert(name.into(), HostFn::Shared(Rc::new(f)));
    }

    /// Remove a registered host function by name, returning `true` if one was
    /// present.
    pub fn unregister(&mut self, name: &str) -> bool {
        self.functions.remove(name).is_some()
    }

    /// Return `true` if a host function is registered under `name`.
    pub fn contains(&self, name: &str) -> bool {
        self.functions.contains_key(name)
    }

    /// Look up a registered host function, cloning its cheap reference-counted
    /// handle so the borrow of the registry ends before invocation.
    pub fn get(&self, name: &str) -> Option<HostFn> {
        self.functions.get(name).cloned()
    }

    /// Number of registered host functions.
    pub fn len(&self) -> usize {
        self.functions.len()
    }

    /// Return `true` if no host functions are registered.
    pub fn is_empty(&self) -> bool {
        self.functions.is_empty()
    }

    /// Iterate over all registered host symbol names in deterministic sorted
    /// order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.functions.keys().map(String::as_str)
    }
}

impl fmt::Debug for HostRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostRegistry")
            .field("names", &self.names().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::Program;
    use alloc::string::ToString;
    use alloc::vec;
    use core::cell::Cell;
    use lira_core::bytecode::DebugInfo;

    fn empty_vm() -> VM {
        VM::new(Program {
            constants: Vec::new(),
            code: Vec::new(),
            entry_point: 0,
            functions: Vec::new(),
            debug_info: DebugInfo::new(),
            source_file: None,
        })
    }

    #[test]
    fn registry_lifecycle_and_deterministic_names() {
        let mut registry = HostRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
        assert!(!registry.contains("gui.set_text"));

        registry.register("gui.set_text", |_vm, _args| Ok(Value::Null));
        registry.register_shared("audio.play", |_vm, _args| Ok(Value::Bool(true)));

        assert!(!registry.is_empty());
        assert_eq!(registry.len(), 2);
        assert!(registry.contains("gui.set_text"));
        assert!(registry.contains("audio.play"));
        assert_eq!(
            registry.names().collect::<Vec<_>>(),
            vec!["audio.play", "gui.set_text"]
        );

        assert!(registry.unregister("gui.set_text"));
        assert!(!registry.unregister("gui.set_text"));
        assert_eq!(registry.len(), 1);
        assert!(!registry.contains("gui.set_text"));
    }

    #[test]
    fn mut_host_fn_rejects_reentrant_invocation_without_panicking() {
        let mut vm = empty_vm();
        vm.register_host_fn("test.reenter", |vm, _args| {
            let handler = vm
                .host_registry()
                .get("test.reenter")
                .expect("registered host fn");
            handler.invoke("test.reenter", vm, &[])
        });

        let handler = vm
            .host_registry()
            .get("test.reenter")
            .expect("registered host fn");
        let err = handler
            .invoke("test.reenter", &mut vm, &[])
            .expect_err("re-entrant FnMut call must return an error");
        assert!(
            err.contains("cannot be invoked re-entrantly")
                && err.contains("register_host_fn_shared"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn shared_host_fn_allows_reentrant_invocation() {
        let mut vm = empty_vm();
        let depth = Rc::new(Cell::new(0_i64));
        let depth_clone = Rc::clone(&depth);

        vm.register_host_fn_shared("test.recurse", move |vm, args| {
            let n = match args.first() {
                Some(Value::Int(n)) => *n,
                _ => return Err("expected int".to_string()),
            };
            depth_clone.set(depth_clone.get() + 1);
            if n <= 0 {
                return Ok(Value::Int(0));
            }
            let handler = vm
                .host_registry()
                .get("test.recurse")
                .expect("registered shared host fn");
            let Value::Int(rest) = handler.invoke("test.recurse", vm, &[Value::Int(n - 1)])? else {
                return Err("expected int".to_string());
            };
            Ok(Value::Int(n + rest))
        });

        let handler = vm
            .host_registry()
            .get("test.recurse")
            .expect("registered shared host fn");
        let result = handler
            .invoke("test.recurse", &mut vm, &[Value::Int(4)])
            .expect("shared host fn should allow re-entrancy");
        assert!(matches!(result, Value::Int(10)), "got {result:?}");
        assert_eq!(depth.get(), 5);
    }
}

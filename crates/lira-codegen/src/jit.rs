//! In-memory JIT lowering and trusted in-process execution.
//!
//! The whole program is compiled to machine code in this process and run
//! immediately. `liblira_rt` is already linked into the compiler binary, so the
//! JIT only has to tell Cranelift where each `lira_rt_*` symbol lives.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use cranelift_jit::{JITBuilder, JITModule};

use lirac::ast::Program;
use lirac::sema::SemanticTables;

use crate::abi::extern_c_symbol_name;
use crate::error::{CodegenError, CodegenResult};
use crate::lower::{Lowerer, ENTRY_SYMBOL};
use crate::runtime::{
    jit_symbols, lira_gc_unregister_all_root_slots, lira_gc_validate_no_reservations, lira_rt_boot,
    lira_rt_collect,
};

// The bundled native runtime owns process-global scheduler and collector
// state. Compilation itself may proceed concurrently, but executing two JIT
// modules at once would race those structures and let one module unregister
// the other's global roots.
static RUNTIME_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock_runtime() -> MutexGuard<'static, ()> {
    RUNTIME_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Compile `program` in memory and run it. Returns the process exit code.
pub fn run(program: &Program, sema: &SemanticTables) -> CodegenResult<i32> {
    run_with_host_symbols(program, sema, &[])
}

/// Compile `program` in memory with host-provided `extern fn` symbols and run
/// it. Returns the process exit code.
///
/// Each `(name, address)` pair is normalized through
/// [`extern_c_symbol_name`], so callers may register either the dotted Lira
/// host name (`"gui.set_text"`), its C-linkable symbol name
/// (`"lira_host_gui_set_text"`), or a plain C identifier (`"host_add"`).
///
/// Host functions must follow the C calling convention (`extern "C"`) with the
/// parameter and return types documented on [`crate::abi::extern_abi_type`].
///
/// # Safety contract
///
/// Every `extern fn` referenced by the compiled program must be present in
/// `host_symbols` with a non-null function pointer whose ABI matches its Lira
/// declaration. Unregistered symbols are rejected with a [`CodegenError`]
/// before JIT finalization rather than falling back to host `dlsym` or
/// aborting the process.
pub fn run_with_host_symbols(
    program: &Program,
    sema: &SemanticTables,
    host_symbols: &[(&str, *const u8)],
) -> CodegenResult<i32> {
    let runtime_symbols = jit_symbols();
    let runtime_names: HashSet<&'static str> =
        runtime_symbols.iter().map(|(name, _)| *name).collect();

    let mut registered_host_symbols: HashMap<String, *const u8> =
        HashMap::with_capacity(host_symbols.len());
    for &(name, address) in host_symbols {
        if name.trim().is_empty() {
            return Err(CodegenError::link("JIT host symbol name cannot be empty"));
        }
        if address.is_null() {
            return Err(CodegenError::link(format!(
                "JIT host symbol `{name}` has a null function address"
            )));
        }
        let c_symbol = extern_c_symbol_name(name);
        if runtime_names.contains(c_symbol.as_str())
            || c_symbol == "main"
            || c_symbol == ENTRY_SYMBOL
            || c_symbol.starts_with("lira__")
        {
            return Err(CodegenError::link(format!(
                "JIT host symbol `{name}` (C symbol `{c_symbol}`) collides with a reserved native runtime symbol"
            )));
        }
        if let Some(&existing) = registered_host_symbols.get(&c_symbol) {
            if existing != address {
                return Err(CodegenError::link(format!(
                    "JIT host symbol `{name}` (C symbol `{c_symbol}`) was registered multiple times with different addresses"
                )));
            }
        } else {
            registered_host_symbols.insert(c_symbol, address);
        }
    }

    let mut builder = JITBuilder::new(cranelift_module::default_libcall_names())
        .map_err(|e| CodegenError::internal(e.to_string()))?;
    for (name, address) in runtime_symbols {
        builder.symbol(name, address);
    }
    for (c_symbol, &address) in &registered_host_symbols {
        builder.symbol(c_symbol.as_str(), address);
    }

    let mut module = JITModule::new(builder);
    let lower_result = {
        let mut lowerer = Lowerer::new(&mut module, program, sema)?;
        lowerer.lower_program(program).map(|entry_id| {
            let referenced = lowerer.referenced_externs().to_vec();
            (entry_id, referenced)
        })
    };
    let (entry_id, referenced_externs) = match lower_result {
        Ok(ok) => ok,
        Err(err) => {
            // SAFETY: No generated code has been finalized or executed.
            unsafe { module.free_memory() };
            return Err(err);
        }
    };

    for ext in &referenced_externs {
        if !registered_host_symbols.contains_key(&ext.c_symbol) {
            // SAFETY: No generated code has been finalized or executed.
            unsafe { module.free_memory() };
            return Err(CodegenError::link(format!(
                "{}:{}: unresolved JIT host symbol `{}` for `extern fn {}` (C symbol `{}`); register it via `jit::run_with_host_symbols`",
                ext.span.line,
                ext.span.column,
                ext.host_name,
                ext.lira_name,
                ext.c_symbol,
            )));
        }
    }

    if let Err(err) = module.finalize_definitions() {
        // SAFETY: Finalization failed before any code was executed.
        unsafe { module.free_memory() };
        return Err(CodegenError::internal(err.to_string()));
    }
    let entry = module.get_finalized_function(entry_id);
    let _runtime_guard = lock_runtime();

    // SAFETY: `entry` points at code Cranelift just compiled and finalised in
    // this process, with the `void(*)(void*)` signature `lower_entry` gives it.
    let exit_code = unsafe {
        let entry: extern "C" fn(*mut u8) = std::mem::transmute(entry);
        lira_rt_boot(entry, std::ptr::null_mut())
    };

    // Global cells point into this temporary JITModule. Drop those root slots
    // before releasing its mappings, then reclaim values owned only by them.
    let reservations_valid = unsafe {
        lira_gc_unregister_all_root_slots();
        lira_rt_collect();
        lira_gc_validate_no_reservations() != 0
    };

    // The program has returned and nothing holds a pointer into its code, so the
    // JIT's executable mappings can go.
    unsafe { module.free_memory() };
    if exit_code == 0 && !reservations_valid {
        return Err(CodegenError::internal(
            "native runtime leaked an allocation reservation",
        ));
    }
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::ffi::OsString;

    struct SelectSeedRestore(Option<OsString>);

    impl Drop for SelectSeedRestore {
        fn drop(&mut self) {
            match self.0.take() {
                Some(seed) => std::env::set_var("LIRA_SELECT_SEED", seed),
                None => std::env::remove_var("LIRA_SELECT_SEED"),
            }
        }
    }

    #[test]
    fn jit_symbol_table_covers_every_declared_runtime_call() {
        let registered: HashSet<&str> = jit_symbols().into_iter().map(|(n, _)| n).collect();
        for name in crate::runtime::symbol_names() {
            assert!(
                registered.contains(name),
                "runtime symbol `{}` is declared for codegen but has no JIT address",
                name
            );
        }
    }

    #[test]
    fn runtime_addresses_resolve() {
        for (name, address) in jit_symbols() {
            assert!(!address.is_null(), "`{}` resolved to a null address", name);
        }
    }

    #[test]
    fn sequential_jit_runs_reload_and_reset_the_select_seed() {
        let _restore = SelectSeedRestore(std::env::var_os("LIRA_SELECT_SEED"));
        let dir = std::env::temp_dir().join(format!("lira-jit-select-seed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create JIT select scratch directory");
        let source_path = dir.join("program.li");

        let first_wins = r#"
            fn main() {
                let ch: Channel<int> = chan(1)
                send(ch, 4)
                select {
                    first = <-ch => { if first != 4 { println(1 / 0) } }
                    second = <-ch => println(1 / 0)
                }
            }
        "#;
        let second_wins = r#"
            fn main() {
                let ch: Channel<int> = chan(1)
                send(ch, 4)
                select {
                    first = <-ch => println(1 / 0)
                    second = <-ch => { if second != 4 { println(1 / 0) } }
                }
            }
        "#;

        for (seed, source) in [("1", first_wins), ("2", second_wins), ("1", first_wins)] {
            std::env::set_var("LIRA_SELECT_SEED", seed);
            std::fs::write(&source_path, source).expect("write JIT select source");
            let status =
                crate::jit_run_in_process(source_path.to_str().expect("utf-8 path"), source);
            assert_eq!(status, Ok(0), "JIT select failed for seed {seed}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}

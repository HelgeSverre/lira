//! In-memory JIT lowering and trusted in-process execution.
//!
//! The whole program is compiled to machine code in this process and run
//! immediately. `liblira_rt` is already linked into the compiler binary, so the
//! JIT only has to tell Cranelift where each `lira_rt_*` symbol lives.

use cranelift_jit::{JITBuilder, JITModule};
use std::sync::{Mutex, MutexGuard};

use lirac::ast::Program;
use lirac::sema::SemanticTables;

use crate::error::{CodegenError, CodegenResult};
use crate::lower::Lowerer;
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
    let mut builder = JITBuilder::new(cranelift_module::default_libcall_names())
        .map_err(|e| CodegenError::internal(e.to_string()))?;
    for (name, address) in jit_symbols() {
        builder.symbol(name, address);
    }

    let mut module = JITModule::new(builder);
    let entry_id = {
        let mut lowerer = Lowerer::new(&mut module, program, sema)?;
        lowerer.lower_program(program)?
    };

    module
        .finalize_definitions()
        .map_err(|e| CodegenError::internal(e.to_string()))?;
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

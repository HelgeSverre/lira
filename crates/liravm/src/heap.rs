//! Heap pointer and interior-mutability abstraction for `std` and `no_std`.
//!
//! Under `feature = "std"`, cyclic-capable heap containers (`Array`, `Tuple`,
//! `Struct`, `Object`, `Interface`, `Closure`) use `gc::{Gc, GcCell}` so
//! reference cycles are reclaimed by the tracing mark-and-sweep collector.
//!
//! Under `not(feature = "std")`, `Gc<T>` aliases `alloc::rc::Rc<T>` and
//! `GcCell<T>` aliases `core::cell::RefCell<T>`. Reference cycles are reclaimed
//! deterministically by the VM-owned, zero-`unsafe` trial-deletion cycle
//! collector in [`crate::cycle_gc`] (invoked via [`crate::VM::collect_garbage`],
//! `Opcode::Collect`, automatic loop-boundary collection, and `VM::drop`).
//! The free-standing [`force_collect`] helper is a no-op under `no_std` because
//! collection is scoped to each [`crate::VM`] instance rather than a
//! thread-local global heap.

#[cfg(feature = "std")]
pub use gc::{Finalize, Gc, GcCell, Trace};

#[cfg(not(feature = "std"))]
pub type Gc<T> = alloc::rc::Rc<T>;

#[cfg(not(feature = "std"))]
pub type GcCell<T> = core::cell::RefCell<T>;

/// Trigger a garbage collection cycle on the thread-local tracing collector
/// when `feature = "std"` is enabled.
///
/// Under `not(feature = "std")`, cycle collection is VM-owned; call
/// [`crate::VM::collect_garbage`] instead.
#[inline]
pub fn force_collect() {
    #[cfg(feature = "std")]
    gc::force_collect();
}

//! Heap pointer and interior-mutability abstraction for `std` and `no_std`.
//!
//! Under `feature = "std"`, cyclic-capable heap containers (`Array`, `Tuple`,
//! `Struct`, `Object`, `Interface`, `Closure`) use `gc::{Gc, GcCell}` so
//! reference cycles are reclaimed by the tracing mark-and-sweep collector.
//!
//! Under `not(feature = "std")`, `Gc<T>` aliases `alloc::rc::Rc<T>`,
//! `GcCell<T>` aliases `core::cell::RefCell<T>`, and [`force_collect`] is a
//! no-op. Note that `no_std` builds do not reclaim reference cycles.

#[cfg(feature = "std")]
pub use gc::{Finalize, Gc, GcCell, Trace};

#[cfg(not(feature = "std"))]
pub type Gc<T> = alloc::rc::Rc<T>;

#[cfg(not(feature = "std"))]
pub type GcCell<T> = core::cell::RefCell<T>;

/// Trigger a garbage collection cycle when the tracing collector is enabled.
///
/// Under `not(feature = "std")`, this is a no-op.
#[inline]
pub fn force_collect() {
    #[cfg(feature = "std")]
    gc::force_collect();
}

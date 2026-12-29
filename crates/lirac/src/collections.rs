//! Map and set aliases shared across `std` and `no_std` builds.

pub(crate) use alloc::collections::{BTreeMap, BTreeSet};
#[cfg(not(feature = "std"))]
pub(crate) use hashbrown::{HashMap, HashSet};
// `hashbrown` backs `HashMap`/`HashSet` when `feature = "std"` is disabled.
#[cfg(feature = "std")]
use hashbrown as _;
#[cfg(feature = "std")]
pub(crate) use std::collections::{HashMap, HashSet};

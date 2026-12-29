//! Zero-`unsafe` trial-deletion cycle collector for `#![no_std]` + `alloc`.
//!
//! Under `not(feature = "std")`, `liravm` represents cyclic-capable heap
//! containers (`Array`, `Tuple`, `Struct`, `Object`, `Interface`, `Closure`)
//! with [`alloc::rc::Rc`] and [`core::cell::RefCell`]. Plain reference counting
//! frees acyclic garbage deterministically, but cannot reclaim reference cycles.
//!
//! [`CycleCollector`] tracks weak handles to heap containers and periodically
//! (or on explicit `collect()` / [`crate::VM::collect_garbage`]) runs a
//! deterministic, zero-`unsafe` reference-count trial-deletion pass:
//!
//! 1. **Upgrade & Prune**: Upgrade every tracked `Weak` handle into a temporary
//!    strong handle, deduplicating by pointer identity and skipping dead weaks.
//! 2. **Discover & Count Internal References**: Transitively discover any
//!    untracked child containers reachable from tracked ones (so the analyzed
//!    subgraph $S$ is closed under outgoing edges), tallying
//!    `internal_refs[child]` and recording adjacency edges. `RefCell::try_borrow`
//!    is used defensively so any unexpectedly borrowed container is treated as
//!    externally rooted rather than panicking.
//! 3. **Identify External Roots**: For each node $i \in S$, compute
//!    `external_rc = strong_count - 1 - internal_refs[i]` (subtracting the
//!    collector's own temporary strong handle). Any node with `external_rc > 0`
//!    is referenced outside $S$ (VM stack, locals, call frames, fibers,
//!    channels, constants, host Rust code, or untracked objects) and is marked
//!    live.
//! 4. **Transitive Mark**: Iterative reachability traversal over the recorded
//!    edges marks every node reachable from an external root as live.
//! 5. **Break Unreachable Cycles**: Any unmarked node is provably unreachable
//!    from both the VM and all external code. Clearing the `RefCell` contents
//!    of unmarked mutable containers (`Array`, `Tuple`, `Struct`, `Object`)
//!    severs every cycle edge; dropping the temporary strong handles then
//!    deallocates the entire unreachable subgraph (including immutable
//!    `Closure` and `Interface` nodes held solely by broken cycles).
//! 6. **Prune Tracked Table**: Drop dead weak entries (`strong_count() == 0`)
//!    and rebuild the deduplication index so freed addresses cannot collide
//!    with future allocations.

#![forbid(unsafe_code)]

#[cfg(not(feature = "std"))]
use crate::collections::{HashMap, HashSet};
#[cfg(not(feature = "std"))]
use crate::value::{ClosureData, InterfaceData, InterfaceMethod, TupleData, Value};
#[cfg(not(feature = "std"))]
use alloc::rc::{Rc, Weak};
#[cfg(not(feature = "std"))]
use alloc::string::String;
#[cfg(not(feature = "std"))]
use alloc::vec;
#[cfg(not(feature = "std"))]
use alloc::vec::Vec;
#[cfg(not(feature = "std"))]
use core::cell::RefCell;

/// Summary statistics from a single cycle-collection pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CycleGcStats {
    /// Number of tracked weak entries present before the collection started.
    pub tracked_before: usize,
    /// Number of live heap containers remaining tracked after collection
    /// completes.
    pub live_after: usize,
    /// Number of unreachable mutable containers whose contents were cleared to
    /// break reference cycles during this collection.
    pub cycles_broken: usize,
}

#[cfg(not(feature = "std"))]
enum WeakNode {
    Array(Weak<RefCell<Vec<Value>>>),
    Tuple(Weak<RefCell<TupleData>>),
    Struct(Weak<RefCell<HashMap<String, Value>>>),
    Object(Weak<RefCell<HashMap<String, Value>>>),
    Interface(Weak<InterfaceData>),
    Closure(Weak<ClosureData>),
}

#[cfg(not(feature = "std"))]
impl WeakNode {
    #[inline]
    fn addr(&self) -> usize {
        match self {
            Self::Array(w) => Weak::as_ptr(w) as usize,
            Self::Tuple(w) => Weak::as_ptr(w) as usize,
            Self::Struct(w) => Weak::as_ptr(w) as usize,
            Self::Object(w) => Weak::as_ptr(w) as usize,
            Self::Interface(w) => Weak::as_ptr(w) as usize,
            Self::Closure(w) => Weak::as_ptr(w) as usize,
        }
    }

    #[inline]
    fn strong_count(&self) -> usize {
        match self {
            Self::Array(w) => w.strong_count(),
            Self::Tuple(w) => w.strong_count(),
            Self::Struct(w) => w.strong_count(),
            Self::Object(w) => w.strong_count(),
            Self::Interface(w) => w.strong_count(),
            Self::Closure(w) => w.strong_count(),
        }
    }

    #[inline]
    fn upgrade(&self) -> Option<StrongNode> {
        match self {
            Self::Array(w) => w.upgrade().map(StrongNode::Array),
            Self::Tuple(w) => w.upgrade().map(StrongNode::Tuple),
            Self::Struct(w) => w.upgrade().map(StrongNode::Struct),
            Self::Object(w) => w.upgrade().map(StrongNode::Object),
            Self::Interface(w) => w.upgrade().map(StrongNode::Interface),
            Self::Closure(w) => w.upgrade().map(StrongNode::Closure),
        }
    }
}

#[cfg(not(feature = "std"))]
enum StrongNode {
    Array(Rc<RefCell<Vec<Value>>>),
    Tuple(Rc<RefCell<TupleData>>),
    Struct(Rc<RefCell<HashMap<String, Value>>>),
    Object(Rc<RefCell<HashMap<String, Value>>>),
    Interface(Rc<InterfaceData>),
    Closure(Rc<ClosureData>),
}

#[cfg(not(feature = "std"))]
#[inline]
fn value_heap_addr(value: &Value) -> Option<usize> {
    match value {
        Value::Array(rc) => Some(Rc::as_ptr(rc) as usize),
        Value::Tuple(rc) => Some(Rc::as_ptr(rc) as usize),
        Value::Struct(rc) => Some(Rc::as_ptr(rc) as usize),
        Value::Object(rc) => Some(Rc::as_ptr(rc) as usize),
        Value::Interface(rc) => Some(Rc::as_ptr(rc) as usize),
        Value::Closure(rc) => Some(Rc::as_ptr(rc) as usize),
        _ => None,
    }
}

#[cfg(not(feature = "std"))]
impl StrongNode {
    #[inline]
    fn from_value(value: &Value) -> Option<(usize, Self)> {
        match value {
            Value::Array(rc) => Some((Rc::as_ptr(rc) as usize, Self::Array(Rc::clone(rc)))),
            Value::Tuple(rc) => Some((Rc::as_ptr(rc) as usize, Self::Tuple(Rc::clone(rc)))),
            Value::Struct(rc) => Some((Rc::as_ptr(rc) as usize, Self::Struct(Rc::clone(rc)))),
            Value::Object(rc) => Some((Rc::as_ptr(rc) as usize, Self::Object(Rc::clone(rc)))),
            Value::Interface(rc) => Some((Rc::as_ptr(rc) as usize, Self::Interface(Rc::clone(rc)))),
            Value::Closure(rc) => Some((Rc::as_ptr(rc) as usize, Self::Closure(Rc::clone(rc)))),
            _ => None,
        }
    }

    #[inline]
    fn downgrade(&self) -> WeakNode {
        match self {
            Self::Array(rc) => WeakNode::Array(Rc::downgrade(rc)),
            Self::Tuple(rc) => WeakNode::Tuple(Rc::downgrade(rc)),
            Self::Struct(rc) => WeakNode::Struct(Rc::downgrade(rc)),
            Self::Object(rc) => WeakNode::Object(Rc::downgrade(rc)),
            Self::Interface(rc) => WeakNode::Interface(Rc::downgrade(rc)),
            Self::Closure(rc) => WeakNode::Closure(Rc::downgrade(rc)),
        }
    }

    #[inline]
    fn strong_count(&self) -> usize {
        match self {
            Self::Array(rc) => Rc::strong_count(rc),
            Self::Tuple(rc) => Rc::strong_count(rc),
            Self::Struct(rc) => Rc::strong_count(rc),
            Self::Object(rc) => Rc::strong_count(rc),
            Self::Interface(rc) => Rc::strong_count(rc),
            Self::Closure(rc) => Rc::strong_count(rc),
        }
    }

    /// Visit every direct child `Value` held by this container.
    ///
    /// Returns `false` if a `RefCell` is currently mutably borrowed externally
    /// so the caller can conservatively keep this node (and its children) live.
    fn visit_children(&self, mut visit: impl FnMut(&Value)) -> bool {
        match self {
            Self::Array(arr) => {
                let Ok(elements) = arr.try_borrow() else {
                    return false;
                };
                for value in elements.iter() {
                    visit(value);
                }
                true
            }
            Self::Tuple(tuple) => {
                let Ok(data) = tuple.try_borrow() else {
                    return false;
                };
                for value in data.elements.iter() {
                    visit(value);
                }
                true
            }
            Self::Struct(map) | Self::Object(map) => {
                let Ok(fields) = map.try_borrow() else {
                    return false;
                };
                for value in fields.values() {
                    visit(value);
                }
                true
            }
            Self::Interface(iface) => {
                visit(&iface.receiver);
                for method in iface.methods.values() {
                    if let InterfaceMethod::Value(value) = method {
                        visit(value);
                    }
                }
                true
            }
            Self::Closure(closure) => {
                for capture in &closure.captures {
                    visit(capture);
                }
                true
            }
        }
    }

    /// Sever outgoing edges of an unreachable mutable container.
    ///
    /// Swaps out the backing collection and drops the `RefMut` borrow guard
    /// *before* dropping the drained elements, so no `RefCell` is ever borrowed
    /// while nested values are dropped. Returns `true` if at least one child
    /// edge was cleared.
    fn clear_children(&self) -> bool {
        match self {
            Self::Array(arr) => {
                let Ok(mut elements) = arr.try_borrow_mut() else {
                    return false;
                };
                if elements.is_empty() {
                    return false;
                }
                let drained = core::mem::take(&mut *elements);
                drop(elements);
                drop(drained);
                true
            }
            Self::Tuple(tuple) => {
                let Ok(mut data) = tuple.try_borrow_mut() else {
                    return false;
                };
                if data.elements.is_empty() {
                    return false;
                }
                let drained = core::mem::take(&mut data.elements);
                drop(data);
                drop(drained);
                true
            }
            Self::Struct(map) | Self::Object(map) => {
                let Ok(mut fields) = map.try_borrow_mut() else {
                    return false;
                };
                if fields.is_empty() {
                    return false;
                }
                let drained = core::mem::take(&mut *fields);
                drop(fields);
                drop(drained);
                true
            }
            Self::Interface(_) | Self::Closure(_) => false,
        }
    }
}

/// VM-owned, zero-`unsafe` trial-deletion cycle collector for `no_std` builds.
#[cfg(not(feature = "std"))]
#[derive(Default)]
pub(crate) struct CycleCollector {
    tracked: Vec<WeakNode>,
    /// Pointer addresses of every entry currently in `tracked`. Because a live
    /// `Weak<T>` keeps the underlying `RcBox` allocation reserved until the
    /// `Weak` is dropped, addresses in `tracked_addrs` remain unique until
    /// pruned during [`Self::collect`].
    tracked_addrs: HashSet<usize>,
}

#[cfg(not(feature = "std"))]
impl CycleCollector {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub(crate) fn track_array(&mut self, rc: &Rc<RefCell<Vec<Value>>>) {
        let addr = Rc::as_ptr(rc) as usize;
        if self.tracked_addrs.insert(addr) {
            self.tracked.push(WeakNode::Array(Rc::downgrade(rc)));
        }
    }

    #[inline]
    pub(crate) fn track_tuple(&mut self, rc: &Rc<RefCell<TupleData>>) {
        let addr = Rc::as_ptr(rc) as usize;
        if self.tracked_addrs.insert(addr) {
            self.tracked.push(WeakNode::Tuple(Rc::downgrade(rc)));
        }
    }

    #[inline]
    pub(crate) fn track_struct(&mut self, rc: &Rc<RefCell<HashMap<String, Value>>>) {
        let addr = Rc::as_ptr(rc) as usize;
        if self.tracked_addrs.insert(addr) {
            self.tracked.push(WeakNode::Struct(Rc::downgrade(rc)));
        }
    }

    #[inline]
    pub(crate) fn track_object(&mut self, rc: &Rc<RefCell<HashMap<String, Value>>>) {
        let addr = Rc::as_ptr(rc) as usize;
        if self.tracked_addrs.insert(addr) {
            self.tracked.push(WeakNode::Object(Rc::downgrade(rc)));
        }
    }

    #[inline]
    pub(crate) fn track_interface(&mut self, rc: &Rc<InterfaceData>) {
        let addr = Rc::as_ptr(rc) as usize;
        if self.tracked_addrs.insert(addr) {
            self.tracked.push(WeakNode::Interface(Rc::downgrade(rc)));
        }
    }

    #[inline]
    pub(crate) fn track_closure(&mut self, rc: &Rc<ClosureData>) {
        let addr = Rc::as_ptr(rc) as usize;
        if self.tracked_addrs.insert(addr) {
            self.tracked.push(WeakNode::Closure(Rc::downgrade(rc)));
        }
    }

    /// Iteratively register `value` and any untracked heap containers reachable
    /// from it, returning the number of newly tracked containers.
    ///
    /// Already-tracked subgraphs short-circuit in O(1) via `tracked_addrs`
    /// (which also prevents infinite loops on cyclic inputs). Any untracked
    /// child inserted directly into an already-tracked container by external
    /// Rust code is still discovered during [`Self::collect`].
    #[inline]
    pub(crate) fn track_value(&mut self, value: &Value) -> usize {
        let Some((root_addr, root_node)) = StrongNode::from_value(value) else {
            return 0;
        };
        if !self.tracked_addrs.insert(root_addr) {
            return 0;
        }
        self.tracked.push(root_node.downgrade());
        let mut newly_tracked = 1usize;
        let mut worklist = vec![root_node];

        while let Some(node) = worklist.pop() {
            node.visit_children(|child| {
                let Some(addr) = value_heap_addr(child) else {
                    return;
                };
                if self.tracked_addrs.insert(addr) {
                    if let Some((_, child_node)) = StrongNode::from_value(child) {
                        self.tracked.push(child_node.downgrade());
                        newly_tracked += 1;
                        worklist.push(child_node);
                    }
                }
            });
        }

        newly_tracked
    }

    /// Count tracked heap containers whose strong reference count is currently
    /// non-zero (live values plus any unreachable cycles awaiting collection).
    pub(crate) fn live_containers(&self) -> usize {
        self.tracked
            .iter()
            .filter(|weak| weak.strong_count() > 0)
            .count()
    }

    /// Execute a full trial-deletion cycle-collection pass.
    pub(crate) fn collect(&mut self) -> CycleGcStats {
        let tracked_before = self.tracked.len();
        if tracked_before == 0 {
            return CycleGcStats::default();
        }

        // Step 1: Upgrade every live Weak handle into a temporary StrongNode,
        // deduplicating by pointer identity.
        let mut nodes: Vec<StrongNode> = Vec::new();
        let mut addr_to_idx: HashMap<usize, usize> = HashMap::new();

        for weak in &self.tracked {
            let addr = weak.addr();
            if addr_to_idx.contains_key(&addr) {
                continue;
            }
            if let Some(strong) = weak.upgrade() {
                let idx = nodes.len();
                addr_to_idx.insert(addr, idx);
                nodes.push(strong);
            }
        }

        if nodes.is_empty() {
            self.tracked.clear();
            self.tracked_addrs.clear();
            self.maybe_shrink();
            return CycleGcStats {
                tracked_before,
                live_after: 0,
                cycles_broken: 0,
            };
        }

        // Step 2: Close `nodes` under outgoing child edges while counting
        // internal references and building adjacency lists.
        let mut internal_refs = vec![0usize; nodes.len()];
        let mut conservatively_rooted = vec![false; nodes.len()];
        let mut edges: Vec<Vec<usize>> = Vec::with_capacity(nodes.len());

        let mut idx = 0;
        while idx < nodes.len() {
            let mut node_edges = Vec::new();
            let mut discovered: Vec<(usize, StrongNode)> = Vec::new();
            let visited_ok = nodes[idx].visit_children(|child| {
                let Some(child_addr) = value_heap_addr(child) else {
                    return;
                };
                if let Some(&child_idx) = addr_to_idx.get(&child_addr) {
                    internal_refs[child_idx] += 1;
                    node_edges.push(child_idx);
                } else if let Some((_, child_strong)) = StrongNode::from_value(child) {
                    let child_idx = nodes.len() + discovered.len();
                    addr_to_idx.insert(child_addr, child_idx);
                    discovered.push((child_addr, child_strong));
                    internal_refs.push(1);
                    conservatively_rooted.push(false);
                    node_edges.push(child_idx);
                }
            });

            if !visited_ok {
                conservatively_rooted[idx] = true;
            }

            edges.push(node_edges);

            for (child_addr, child_strong) in discovered {
                if self.tracked_addrs.insert(child_addr) {
                    self.tracked.push(child_strong.downgrade());
                }
                nodes.push(child_strong);
            }

            idx += 1;
        }

        // Step 3: Identify external roots.
        //
        // `nodes[i]` holds +1 temporary strong reference created in Step 1/2.
        // Any remaining strong references beyond `internal_refs[i]` must live
        // outside `nodes` (VM stack/locals/frames/fibers/channels/constants,
        // host Rust code, or untracked containers outside `nodes`).
        let node_count = nodes.len();
        let mut live = vec![false; node_count];
        let mut worklist: Vec<usize> = Vec::new();

        for i in 0..node_count {
            let total_rc = nodes[i].strong_count();
            let external_rc = total_rc.saturating_sub(1).saturating_sub(internal_refs[i]);
            if external_rc > 0 || conservatively_rooted[i] {
                live[i] = true;
                worklist.push(i);
            }
        }

        // Step 4: Transitive reachability mark from all external roots.
        while let Some(i) = worklist.pop() {
            for &child_idx in &edges[i] {
                if !live[child_idx] {
                    live[child_idx] = true;
                    worklist.push(child_idx);
                }
            }
        }

        // Step 5: Break unreachable cycles by clearing every unmarked mutable
        // container. Unmarked nodes are provably unreachable from both the VM
        // and external code.
        let mut cycles_broken = 0usize;
        for (node, &is_live) in nodes.iter().zip(live.iter()) {
            if !is_live && node.clear_children() {
                cycles_broken += 1;
            }
        }

        // Release temporary strong handles so every unreachable node (including
        // immutable `Closure` and `Interface` nodes previously kept alive by
        // broken cycles) drops to `strong_count == 0` immediately.
        drop(nodes);

        // Step 6: Prune dead weak handles and rebuild the deduplication set.
        self.tracked_addrs.clear();
        self.tracked
            .retain(|weak| weak.strong_count() > 0 && self.tracked_addrs.insert(weak.addr()));
        self.maybe_shrink();

        CycleGcStats {
            tracked_before,
            live_after: self.tracked.len(),
            cycles_broken,
        }
    }

    fn maybe_shrink(&mut self) {
        const MIN_SHRINK_CAP: usize = 1024;
        if self.tracked.capacity() > MIN_SHRINK_CAP
            && self.tracked.capacity() > self.tracked.len().saturating_mul(4)
        {
            self.tracked.shrink_to(self.tracked.len().max(256));
        }
        if self.tracked_addrs.capacity() > MIN_SHRINK_CAP
            && self.tracked_addrs.capacity() > self.tracked_addrs.len().saturating_mul(4)
        {
            self.tracked_addrs
                .shrink_to(self.tracked_addrs.len().max(256));
        }
    }
}

#[cfg(all(test, not(feature = "std")))]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn self_referential_object_and_duplicate_self_edges_are_reclaimed() {
        let mut gc = CycleCollector::new();

        {
            let obj = Rc::new(RefCell::new(HashMap::new()));
            gc.track_object(&obj);
            obj.borrow_mut()
                .insert("self1".to_string(), Value::Object(Rc::clone(&obj)));
            obj.borrow_mut()
                .insert("self2".to_string(), Value::Object(Rc::clone(&obj)));
        }

        // Dropped external root, still leaked due to two self-edges.
        assert_eq!(gc.live_containers(), 1);

        let stats = gc.collect();
        assert_eq!(stats.tracked_before, 1);
        assert_eq!(stats.live_after, 0);
        assert_eq!(stats.cycles_broken, 1);
        assert_eq!(gc.live_containers(), 0);
    }

    #[test]
    fn three_node_mutual_cycle_is_reclaimed() {
        let mut gc = CycleCollector::new();

        {
            let a = Rc::new(RefCell::new(Vec::new()));
            let b = Rc::new(RefCell::new(HashMap::new()));
            let c = Rc::new(RefCell::new(TupleData::sealed(Vec::new())));
            gc.track_array(&a);
            gc.track_struct(&b);
            gc.track_tuple(&c);

            a.borrow_mut().push(Value::Struct(Rc::clone(&b)));
            b.borrow_mut()
                .insert("next".to_string(), Value::Tuple(Rc::clone(&c)));
            c.borrow_mut().elements.push(Value::Array(Rc::clone(&a)));
        }

        assert_eq!(gc.live_containers(), 3);
        let stats = gc.collect();
        assert_eq!(stats.tracked_before, 3);
        assert_eq!(stats.live_after, 0);
        assert_eq!(stats.cycles_broken, 3);
        assert_eq!(gc.live_containers(), 0);
    }

    #[test]
    fn closure_and_interface_method_cycles_are_reclaimed() {
        let mut gc = CycleCollector::new();

        {
            // Closure <-> Array cycle
            let arr = Rc::new(RefCell::new(Vec::new()));
            let closure = Rc::new(ClosureData {
                code_offset: 7,
                captures: vec![Value::Array(Rc::clone(&arr))],
            });
            arr.borrow_mut().push(Value::Closure(Rc::clone(&closure)));
            gc.track_value(&Value::Array(arr));

            // Interface (receiver + method witness) <-> Object cycle
            let obj = Rc::new(RefCell::new(HashMap::new()));
            let witness = Rc::new(ClosureData {
                code_offset: 13,
                captures: vec![Value::Object(Rc::clone(&obj))],
            });
            let mut methods = HashMap::new();
            methods.insert(
                "run".to_string(),
                InterfaceMethod::Value(Value::Closure(witness)),
            );
            let iface = Rc::new(InterfaceData {
                receiver: Value::Object(Rc::clone(&obj)),
                methods,
            });
            obj.borrow_mut()
                .insert("iface".to_string(), Value::Interface(Rc::clone(&iface)));
            gc.track_value(&Value::Object(obj));
        }

        assert_eq!(gc.live_containers(), 5);
        let stats = gc.collect();
        assert_eq!(stats.tracked_before, 5);
        assert_eq!(stats.live_after, 0);
        assert_eq!(stats.cycles_broken, 2);
        assert_eq!(gc.live_containers(), 0);
    }

    #[test]
    fn externally_held_cycle_and_borrowed_container_are_preserved() {
        let mut gc = CycleCollector::new();

        // Live cycle held externally through a Closure
        let live_arr = Rc::new(RefCell::new(Vec::new()));
        let live_closure = Rc::new(ClosureData {
            code_offset: 42,
            captures: vec![Value::Array(Rc::clone(&live_arr))],
        });
        live_arr
            .borrow_mut()
            .push(Value::Closure(Rc::clone(&live_closure)));
        live_arr.borrow_mut().push(Value::Int(99));
        gc.track_value(&Value::Closure(Rc::clone(&live_closure)));
        // Drop the array handle, keeping ONLY the closure rooted externally.
        drop(live_arr);

        // Unreachable sibling cycle
        {
            let dead = Rc::new(RefCell::new(Vec::new()));
            dead.borrow_mut().push(Value::Array(Rc::clone(&dead)));
            gc.track_array(&dead);
        }

        // Borrowed container whose child would otherwise look unreachable if
        // borrow_mut weren't handled defensively.
        let borrowed_parent = Rc::new(RefCell::new(Vec::new()));
        let borrowed_child = Rc::new(RefCell::new(Vec::new()));
        borrowed_child
            .borrow_mut()
            .push(Value::Array(Rc::clone(&borrowed_child)));
        borrowed_parent
            .borrow_mut()
            .push(Value::Array(Rc::clone(&borrowed_child)));
        gc.track_array(&borrowed_parent);
        gc.track_array(&borrowed_child);
        drop(borrowed_child);

        let _active_borrow = borrowed_parent.borrow_mut();

        let stats = gc.collect();
        assert_eq!(stats.cycles_broken, 1, "only the unreachable sibling dies");
        assert_eq!(
            stats.live_after, 4,
            "live closure+arr and borrowed pair stay"
        );

        // Verify the externally rooted closure's captured array is completely intact.
        match live_closure.captures.first() {
            Some(Value::Array(arr)) => {
                let elems = arr.borrow();
                assert_eq!(elems.len(), 2);
                assert!(matches!(elems[0], Value::Closure(_)));
                assert!(matches!(elems[1], Value::Int(99)));
            }
            other => panic!("expected intact captured array, got {other:?}"),
        }

        drop(_active_borrow);
        drop(borrowed_parent);
        drop(live_closure);

        let stats2 = gc.collect();
        assert_eq!(stats2.live_after, 0);
        assert_eq!(gc.live_containers(), 0);
    }

    #[test]
    fn untracked_child_inserted_into_tracked_container_is_discovered_and_reclaimed() {
        let mut gc = CycleCollector::new();

        {
            let tracked = Rc::new(RefCell::new(Vec::new()));
            gc.track_array(&tracked);

            // External code constructs `untracked` without notifying `gc` and
            // ties it into a cycle with `tracked`.
            let untracked = Rc::new(RefCell::new(Vec::new()));
            tracked
                .borrow_mut()
                .push(Value::Array(Rc::clone(&untracked)));
            untracked
                .borrow_mut()
                .push(Value::Array(Rc::clone(&tracked)));
        }

        let stats = gc.collect();
        assert_eq!(stats.live_after, 0);
        assert_eq!(stats.cycles_broken, 2);
        assert_eq!(gc.live_containers(), 0);
    }

    #[test]
    fn deep_chain_does_not_overflow_stack_and_deduplicates_tracking() {
        let mut gc = CycleCollector::new();
        const DEPTH: usize = 5_000;

        {
            let head = Rc::new(RefCell::new(Vec::new()));
            let mut cur = Rc::clone(&head);
            for _ in 0..DEPTH {
                let next = Rc::new(RefCell::new(Vec::new()));
                cur.borrow_mut().push(Value::Array(Rc::clone(&next)));
                cur = next;
            }
            // Close the loop from tail back to head.
            cur.borrow_mut().push(Value::Array(Rc::clone(&head)));

            let root = Value::Array(head);
            assert_eq!(gc.track_value(&root), DEPTH + 1);
            // Second track_value on the same graph must short-circuit.
            assert_eq!(gc.track_value(&root), 0);
        }

        assert_eq!(gc.live_containers(), DEPTH + 1);
        let stats = gc.collect();
        assert_eq!(stats.live_after, 0);
        assert_eq!(stats.cycles_broken, DEPTH + 1);
        assert_eq!(gc.live_containers(), 0);
    }
}

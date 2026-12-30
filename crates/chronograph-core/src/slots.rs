//! Scratch arrays with a value for each node of a version.
//!
//! Handles grow with the names that a lineage has ever had, so an array with a slot for each handle
//! below the version's bound can be much larger than the version (a small branch after a large
//! import). Everything that keeps such values asks [`dense`] and takes the array while that has at
//! most [`SLOTS_PER_ELEMENT`] slots per node and edge. Beyond, only the version's nodes have slots,
//! in the order of their handles, and a handle finds its slot by binary search. Results do not
//! depend on the choice: slots are in the order of the handles either way.
//!
//! [`with_slots`] makes the choice once for a whole computation, which is compiled for both, so
//! that an array over all handles costs what it costs without this module.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut, Index, IndexMut};
use std::sync::Arc;

use crate::graph::GraphState;
use crate::pvec::{PVec, Slot};
use crate::symbols::Handle;

/// An array over all handles below the bound has at most this many slots per node and edge.
const SLOTS_PER_ELEMENT: usize = 16;

/// Whether an array over all handles below `bound` is in proportion to a version of this size.
pub(crate) fn dense(nodes: usize, edges: usize, bound: usize) -> bool {
    #[cfg(test)]
    if let Some(choice) = CHOICE.get() {
        return choice;
    }
    bound <= SLOTS_PER_ELEMENT.saturating_mul(nodes.saturating_add(edges))
}

#[cfg(test)]
thread_local! {
    /// What [`dense`] answers on this thread, whatever the size.
    pub(crate) static CHOICE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn dense_in(state: &GraphState) -> bool {
    dense(state.node_count(), state.edge_count, state.bound)
}

/// Which handles have a slot, and where.
pub(crate) trait Slots: Copy {
    fn count(self) -> usize;
    /// The slot of `h`, which must be a node of the version.
    fn at(self, h: Handle) -> usize;
    fn handle(self, slot: usize) -> Handle;
    /// The entries of a table by handle that belong to the slots.
    fn select(self, table: Arc<[u32]>) -> Arc<[u32]>;
    /// The trie by handle with the values of the slots: the same blocks and height either way.
    fn trie<T: Slot>(self, values: Vec<T>) -> PVec<T>;

    fn array<T: Clone>(self, value: T) -> PerNode<Self, Vec<T>> {
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::HANDLE_SLOTS, self.count());
        PerNode {
            slots: self,
            values: vec![value; self.count()],
        }
    }
}

/// A slot for each handle below the bound.
#[derive(Clone, Copy)]
pub(crate) struct All(pub(crate) usize);

impl Slots for All {
    #[inline]
    fn count(self) -> usize {
        self.0
    }
    #[inline]
    fn at(self, h: Handle) -> usize {
        h as usize
    }
    #[inline]
    fn handle(self, slot: usize) -> Handle {
        slot as Handle
    }
    fn select(self, table: Arc<[u32]>) -> Arc<[u32]> {
        table
    }
    fn trie<T: Slot>(self, values: Vec<T>) -> PVec<T> {
        PVec::from_dense(&values)
    }
}

/// A slot for each of these handles, which are in ascending order, in a version with the given
/// bound.
#[derive(Clone, Copy)]
pub(crate) struct Few<'a>(pub(crate) &'a [Handle], pub(crate) usize);

impl Slots for Few<'_> {
    #[inline]
    fn count(self) -> usize {
        self.0.len()
    }
    #[inline]
    fn at(self, h: Handle) -> usize {
        self.0.binary_search(&h).expect("a node of the version")
    }
    #[inline]
    fn handle(self, slot: usize) -> Handle {
        self.0[slot]
    }
    fn select(self, table: Arc<[u32]>) -> Arc<[u32]> {
        self.0.iter().map(|&h| table[h as usize]).collect()
    }
    fn trie<T: Slot>(self, values: Vec<T>) -> PVec<T> {
        let entries = self.0.iter().map(|&h| h as usize).zip(values);
        PVec::from_sorted_within(self.1, entries.filter(|(_, v)| !v.is_vacant()))
    }
}

/// The version's nodes if only they shall have slots.
pub(crate) fn few(state: &GraphState) -> Option<Vec<Handle>> {
    (!dense_in(state)).then(|| state.nodes.iter().map(|(h, _)| h as Handle).collect())
}

/// Evaluates an expression with the [`Slots`] that suit a version.
macro_rules! with_slots {
    ($state:expr, $slots:ident => $body:expr) => {{
        let state: &$crate::graph::GraphState = $state;
        match $crate::slots::few(state) {
            None => {
                let $slots = $crate::slots::All(state.bound);
                $body
            }
            Some(handles) => {
                let $slots = $crate::slots::Few(&handles, state.bound);
                $body
            }
        }
    }};
}
pub(crate) use with_slots;

/// An array indexed by handle.
pub(crate) struct PerNode<S, V> {
    pub(crate) slots: S,
    /// The values by slot.
    pub(crate) values: V,
}

/// Ranks of the nodes in the order of their IDs.
pub(crate) type NodeRanks<S> = PerNode<S, Arc<[u32]>>;

impl<S: Slots, T: Slot> PerNode<S, Vec<T>> {
    pub(crate) fn into_trie(self) -> PVec<T> {
        self.slots.trie(self.values)
    }
}

impl<T, S: Slots, V: Deref<Target = [T]>> Index<Handle> for PerNode<S, V> {
    type Output = T;
    #[inline]
    fn index(&self, h: Handle) -> &T {
        &self.values[self.slots.at(h)]
    }
}

impl<T, S: Slots, V: DerefMut<Target = [T]>> IndexMut<Handle> for PerNode<S, V> {
    #[inline]
    fn index_mut(&mut self, h: Handle) -> &mut T {
        &mut self.values[self.slots.at(h)]
    }
}

/// Numbers by handle for a computation that reaches only some of the nodes and looks up few enough
/// for one more branch each time: an array, or a hash table with the numbers that were set.
pub(crate) enum Numbers {
    Array(Vec<u32>),
    /// With the number of every handle that is not in the table.
    Map(HashMap<Handle, u32>, u32),
}

impl Numbers {
    /// `default` for every handle of a version.
    pub(crate) fn new(state: &GraphState, default: u32) -> Self {
        if dense_in(state) {
            #[cfg(test)]
            crate::graph::work::add(&crate::graph::work::HANDLE_SLOTS, state.bound);
            Numbers::Array(vec![default; state.bound])
        } else {
            Numbers::Map(HashMap::new(), default)
        }
    }

    /// Like [`Numbers::new`] if only `reached` handles are going to get a number: allocating the
    /// array costs about as much as a thousand hash lookups.
    pub(crate) fn for_some(state: &GraphState, reached: usize, default: u32) -> Self {
        if reached.saturating_mul(1024) >= state.bound {
            Self::new(state, default)
        } else {
            Numbers::Map(HashMap::with_capacity(reached), default)
        }
    }

    #[inline]
    pub(crate) fn get(&self, h: Handle) -> u32 {
        match self {
            Numbers::Array(v) => v[h as usize],
            Numbers::Map(m, default) => m.get(&h).copied().unwrap_or(*default),
        }
    }

    #[inline]
    pub(crate) fn set(&mut self, h: Handle, n: u32) {
        match self {
            Numbers::Array(v) => v[h as usize] = n,
            Numbers::Map(m, _) => {
                m.insert(h, n);
            }
        }
    }
}

//! External consumer example: incremental algorithms written against `chronograph-core`'s
//! public API only (no access to storage internals).
//!
//! * [`SelfLoopCount`] keeps the number of self-loops.
//! * [`OutDegreeHistogram`] keeps `degree -> number of nodes` (out-degree for directed graphs,
//!   incident-edge count for undirected graphs, self-loops counted once).
//!
//! Both handle insertions *and deletions* incrementally from the normalized net delta.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};

use chronograph_core::{DeltaPath, IncrementalAlgorithm, Result, Snapshot, Updated};

/// Number of self-loops in a version.
#[derive(Clone, Copy, Debug, Default)]
pub struct SelfLoopCount;

impl IncrementalAlgorithm for SelfLoopCount {
    type State = u64;

    fn build(&self, view: &Snapshot) -> Result<u64> {
        let mut n = 0;
        view.for_each_edge(|u, v, _| n += u64::from(u == v));
        Ok(n)
    }

    fn advance(
        &self,
        previous: &u64,
        delta: &DeltaPath<'_>,
        _target: &Snapshot,
    ) -> Result<Updated<u64>> {
        let mut n = *previous;
        for e in delta.net_edges().into_iter().filter(|e| e.u == e.v) {
            match (e.before.is_some(), e.after.is_some()) {
                (false, true) => n += 1,
                (true, false) => n -= 1,
                _ => {}
            }
        }
        Ok(Updated::incremental(n))
    }
}

/// Out-degree histogram state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DegreeState {
    /// Degree of every node.
    pub degrees: HashMap<String, usize>,
    /// `degree -> number of nodes with that degree` (zero counts are omitted).
    pub histogram: BTreeMap<usize, usize>,
}

impl DegreeState {
    fn bump(&mut self, degree: usize, delta: isize) {
        let entry = self.histogram.entry(degree).or_insert(0);
        *entry = entry
            .checked_add_signed(delta)
            .expect("histogram never negative");
        if *entry == 0 {
            self.histogram.remove(&degree);
        }
    }

    fn set_degree(&mut self, node: &str, degree: Option<usize>) {
        if let Some(old) = self.degrees.remove(node) {
            self.bump(old, -1);
        }
        if let Some(new) = degree {
            self.degrees.insert(node.to_string(), new);
            self.bump(new, 1);
        }
    }
}

/// Maintains an out-degree histogram.
#[derive(Clone, Copy, Debug, Default)]
pub struct OutDegreeHistogram;

impl IncrementalAlgorithm for OutDegreeHistogram {
    type State = DegreeState;

    fn build(&self, view: &Snapshot) -> Result<DegreeState> {
        let mut state = DegreeState::default();
        let mut ids = Vec::new();
        view.for_each_node(|n| ids.push(n.to_string()));
        for id in ids {
            let d = view.out_degree(&id)?;
            state.set_degree(&id, Some(d));
        }
        Ok(state)
    }

    fn advance(
        &self,
        previous: &DegreeState,
        delta: &DeltaPath<'_>,
        _target: &Snapshot,
    ) -> Result<Updated<DegreeState>> {
        let mut state = previous.clone();
        let nodes = delta.net_nodes();
        for n in nodes.iter().filter(|n| n.after && !n.before) {
            state.set_degree(n.id, Some(0));
        }
        for e in delta.net_edges() {
            let change: isize = match (e.before.is_some(), e.after.is_some()) {
                (false, true) => 1,
                (true, false) => -1,
                _ => continue, // reweight: no degree change
            };
            let mut endpoints = vec![e.u];
            if !delta.is_directed() && e.u != e.v {
                endpoints.push(e.v);
            }
            for node in endpoints {
                let old = state.degrees.get(node).copied().unwrap_or(0);
                let new = old
                    .checked_add_signed(change)
                    .expect("degree never negative");
                state.set_degree(node, Some(new));
            }
        }
        for n in nodes.iter().filter(|n| n.before && !n.after) {
            state.set_degree(n.id, None);
        }
        Ok(Updated::incremental(state))
    }
}

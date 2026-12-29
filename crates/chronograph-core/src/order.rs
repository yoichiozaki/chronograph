//! What the decisions and counters of the incremental indexes follow: IDs and sizes.
//!
//! A handle is the place at which the lineage first saw an ID, on whatever branch, and the handles
//! below a version's `bound` may belong to other branches. So nothing that an index decides or
//! counts may follow handles: two versions with equal histories would differ in the work of their
//! indexes, or in the choice between an update and a rebuild, by what a discarded branch did. An
//! index takes changes in the order of their IDs ([`IdOrder`]). Adjacency lists have that order, too,
//! and so has everything a search finds that starts in it. Work budgets ([`budget`]) grow with the
//! nodes and edges of the version.
//!
//! What follows handles nevertheless is the storage: which nodes share a block of a persistent
//! vector (`copied_blocks`), and how long a dense array has to be.

use std::cmp::Ordering;
use std::sync::Arc;

use crate::cancel;
use crate::graph::Snapshot;
use crate::symbols::{Handle, NamesView};

/// The order of the IDs behind handles. Compares through the lineage's rank table when it covers
/// the version (interning never changes the relative order of IDs), by the bytes of the IDs
/// otherwise; both give the same order.
pub(crate) struct IdOrder {
    names: NamesView,
    ranks: Option<Arc<[u32]>>,
}

impl IdOrder {
    /// The order for about `k` nodes or edges of `snapshot` or its ancestors. A missing rank table is
    /// computed if `k` is large enough to pay for it, like for the neighbors in a batch of edges.
    pub(crate) fn new(snapshot: &Snapshot, k: usize) -> Self {
        let compute = k.saturating_mul(4) >= snapshot.state().bound;
        IdOrder {
            names: snapshot.names(),
            ranks: snapshot.tie_ranks(compute),
        }
    }

    /// The order without a rank table.
    #[cfg(test)]
    pub(crate) fn by_bytes(snapshot: &Snapshot) -> Self {
        IdOrder {
            names: snapshot.names(),
            ranks: None,
        }
    }

    pub(crate) fn cmp(&self, a: Handle, b: Handle) -> Ordering {
        match &self.ranks {
            Some(ranks) => ranks[a as usize].cmp(&ranks[b as usize]),
            None => self.names.get(a).cmp(self.names.get(b)),
        }
    }

    /// The rank table, if there is one.
    pub(crate) fn ranks(&self) -> Option<&[u32]> {
        self.ranks.as_deref()
    }

    /// The endpoints of an undirected edge, the one with the smaller ID first.
    pub(crate) fn ends(&self, u: Handle, v: Handle) -> (Handle, Handle) {
        if self.cmp(u, v) == Ordering::Greater {
            (v, u)
        } else {
            (u, v)
        }
    }

    pub(crate) fn sort(&self, nodes: &mut [Handle]) {
        cancel::sort_by(nodes, |&a, &b| self.cmp(a, b));
    }

    /// Sorts arcs by their tails, then by their heads.
    pub(crate) fn sort_arcs(&self, arcs: &mut [(Handle, Handle)]) {
        cancel::sort_by(arcs, |x, y| {
            self.cmp(x.0, y.0).then_with(|| self.cmp(x.1, y.1))
        });
    }

    /// Sorts the edges of a graph like [`Snapshot::edges`]: undirected ones are turned to begin
    /// with the smaller ID.
    pub(crate) fn sort_edges(&self, edges: &mut [(Handle, Handle)], directed: bool) {
        if !directed {
            for e in edges.iter_mut() {
                *e = self.ends(e.0, e.1);
            }
        }
        self.sort_arcs(edges);
    }
}

/// The IDs of the endpoints of an edge as [`Snapshot::edges`] lists them: the smaller one first if
/// the graph is undirected.
pub(crate) fn end_ids(names: &NamesView, directed: bool, (u, v): (Handle, Handle)) -> (&str, &str) {
    let (u, v) = (names.get(u), names.get(v));
    if directed || u <= v { (u, v) } else { (v, u) }
}

/// The work that one update may do before it rebuilds: `work`, which the caller derives from the
/// numbers of nodes and edges, but at least `least`, so that small graphs are always updated.
pub(crate) fn budget(work: usize, least: u64) -> u64 {
    #[cfg(test)]
    if let Some(limit) = EXACT.get() {
        return limit;
    }
    #[cfg(test)]
    let least = LEAST.get().unwrap_or(least);
    (work as u64).max(least)
}

#[cfg(test)]
thread_local! {
    /// Override even the graph-size term for boundary tests.
    pub(crate) static EXACT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// Replaces the least work of [`budget`] on this thread, so that updates of small graphs run
    /// out of it.
    pub(crate) static LEAST: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

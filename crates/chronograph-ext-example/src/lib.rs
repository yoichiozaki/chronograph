//! External consumer example: incremental algorithms written against `chronograph-core`'s
//! public API only (no access to storage internals).
//!
//! * [`SelfLoopCount`] keeps the number of self-loops.
//! * [`OutDegreeHistogram`] keeps `degree -> number of nodes` (out-degree for directed graphs,
//!   incident-edge count for undirected graphs, self-loops counted once).
//!
//! Both handle insertions *and deletions* incrementally from the normalized net delta, without
//! storing or visiting every node: the histogram reads the degrees of the nodes a change touched
//! from the target version. An update of the self-loop count costs what the change costs. One of
//! the histogram can cost more: as soon as a degree changes it copies the whole map, one entry per
//! *distinct* degree. A graph of `m` edges has at most `2 * sqrt(m) + 1` of those.
#![doc(
    html_logo_url = "https://yoichiozaki.github.io/chronograph/assets/icon.svg",
    html_favicon_url = "https://yoichiozaki.github.io/chronograph/assets/icon.svg"
)]
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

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

/// Out-degree histogram state: `degree -> number of nodes with that degree` (zero counts are
/// omitted), and nothing per node. Its size is the number of distinct degrees. A version whose net
/// changes leave every degree as it was shares the histogram of its parent; any other version has
/// a full copy of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DegreeState {
    histogram: Arc<BTreeMap<usize, usize>>,
}

impl DegreeState {
    /// `degree -> number of nodes with that degree`.
    pub fn histogram(&self) -> &BTreeMap<usize, usize> {
        &self.histogram
    }

    /// Whether both states are the very same histogram allocation (no copy was made).
    pub fn shares_histogram_with(&self, other: &DegreeState) -> bool {
        Arc::ptr_eq(&self.histogram, &other.histogram)
    }
}

fn bump(histogram: &mut BTreeMap<usize, usize>, degree: usize, delta: isize) {
    let entry = histogram.entry(degree).or_insert(0);
    *entry = entry
        .checked_add_signed(delta)
        .expect("histogram never negative");
    if *entry == 0 {
        histogram.remove(&degree);
    }
}

/// Maintains an out-degree histogram.
#[derive(Clone, Copy, Debug, Default)]
pub struct OutDegreeHistogram;

impl IncrementalAlgorithm for OutDegreeHistogram {
    type State = DegreeState;

    fn build(&self, view: &Snapshot) -> Result<DegreeState> {
        let mut histogram = BTreeMap::new();
        let mut failure = None;
        view.for_each_node(|id| match view.out_degree(id) {
            Ok(d) => bump(&mut histogram, d, 1),
            Err(e) => {
                failure.get_or_insert(e);
            }
        });
        match failure {
            Some(e) => Err(e),
            None => Ok(DegreeState {
                histogram: Arc::new(histogram),
            }),
        }
    }

    /// Only the nodes a net change touches can change their degree. For each of them the new
    /// degree is read from `target` and the old one is the new degree minus the net change of
    /// its incident edges (a removed node lost all of them), so the update costs
    /// `O(k log n)` for `k` touched nodes plus, when a degree changed, one copy of the histogram:
    /// `O(d)` for `d` distinct degrees.
    fn advance(
        &self,
        previous: &DegreeState,
        delta: &DeltaPath<'_>,
        target: &Snapshot,
    ) -> Result<Updated<DegreeState>> {
        let mut change: BTreeMap<&str, isize> = BTreeMap::new();
        let edges = delta.net_edges();
        for e in &edges {
            let step: isize = match (e.before.is_some(), e.after.is_some()) {
                (false, true) => 1,
                (true, false) => -1,
                _ => continue, // reweight: no degree change
            };
            *change.entry(e.u).or_insert(0) += step;
            if !delta.is_directed() && e.u != e.v {
                *change.entry(e.v).or_insert(0) += step;
            }
        }
        // Added and removed nodes, with whether they exist before and after.
        let nodes = delta.net_nodes();
        let existence: BTreeMap<&str, (bool, bool)> =
            nodes.iter().map(|n| (n.id, (n.before, n.after))).collect();
        for n in &nodes {
            change.entry(n.id).or_insert(0);
        }
        let mut state = previous.clone(); // shares the histogram until a degree changes
        for (node, net) in change {
            let (before, after) = existence.get(node).copied().unwrap_or((true, true));
            let now = if after { target.out_degree(node)? } else { 0 };
            let old = now
                .checked_add_signed(-net)
                .expect("the net change never exceeds the old degree");
            let (old, new) = (before.then_some(old), after.then_some(now));
            if old != new {
                // Clones the whole map the first time, because the parent still holds it.
                let histogram = Arc::make_mut(&mut state.histogram);
                if let Some(d) = old {
                    bump(histogram, d, -1);
                }
                if let Some(d) = new {
                    bump(histogram, d, 1);
                }
            }
        }
        Ok(Updated::incremental(state))
    }
}

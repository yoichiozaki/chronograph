//! Maximum `s`-`t` flow and the canonical minimum cut, maintained across versions.
//!
//! Edge weights are capacities. On a directed graph every arc carries flow in its direction; on
//! an undirected graph an edge of capacity `c` carries up to `c` in either direction.
//! Self-loops never carry flow. The index stores one maximum flow as *net* flows per node pair
//! (persistent per-node buckets of nonzero values, [`crate::pvec`]), the flow value, and the
//! source side of the **minimal minimum cut** (a persistent set of handles): the nodes reachable
//! from the source in the residual graph. That set is the same for every maximum flow, so it is canonical, and the
//! arcs leaving it are saturated with a total capacity equal to the flow value.
//!
//! Builds run Dinic's algorithm (BFS levels, blocking flows by iterative DFS with current-arc
//! pointers). Advancing to a descendant starts from the previous flow:
//!
//! * insertions and capacity increases keep the previous flow feasible and can only enlarge the
//!   residual graph, so the previous source side `S` can only grow. The index first searches only
//!   from the new residual arcs that leave `S` (the idea of reusing the previous solution's search
//!   trees in dynamic graph cuts, Kohli and Torr): if that search misses the sink, the previous
//!   flow is still maximum and `S` grows by the nodes it reached. That reads the adjacency lists of
//!   these nodes instead of those of the whole source side ([`FlowStats::reused_cut`]); growing
//!   the set path-copies only the trie paths to the new members and shares every other block.
//!   Otherwise Dinic continues from the previous flow (often a few augmenting paths plus one
//!   residual search proving maximality);
//! * under the `Conservative` policy (default) any removal or capacity decrease rebuilds with a
//!   reason; under `Dynamic` those that neither cut the flow nor close a residual arc between two
//!   nodes of `S` leave the search above possible, `S` losing the removed nodes. Otherwise the
//!   flow on every pair whose new capacity is too small is cut back first, then the net surplus of
//!   each node is rerouted along residual paths to a node with a deficit or to a terminal, the
//!   remaining deficits are filled from a terminal, and Dinic restores maximality;
//! * a flow of value 0 leaves nothing to continue from, so an update that would run Dinic on one
//!   rebuilds, that is solves from zero, with a reason: when the previous flow was 0 and the
//!   search from the new arcs reaches the sink, or spends its budget (an estimated eighth of the entries
//!   a level search over the old source side would examine, at least 4,096), or `S` may have
//!   shrunk; and when the repairs leave a flow of 0 and the sink can still be reached.
//!
//! The flow value and the cut are unique, so every incremental result equals a fresh build. The
//! flow is not, but it follows from the version and its history: searches start from nodes and
//! arcs in ID order (see [`crate::order`]). Repairs whose rerouting searches exceed
//! `max(4096, 4 (n + 2m))` adjacency entries rebuild with a reason. Dinic phases are not budgeted.
//! Continuing from a feasible flow keeps Dinic's own bound (at most `n − 1` phases, each a BFS
//! and a blocking flow), but not the work of a solve from zero on the same version: the previous
//! flow can force augmenting paths of many different lengths, one phase each (`k` disjoint
//! alternating chains whose old matching is shifted need `k + 1` phases where a fresh solve
//! needs two).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;

use crate::cancel::{self, Ticker};
use crate::diff::{ValueChange, changed_values, compose, first_loss};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Neighbors, Snapshot, bucket_find};
use crate::order::{IdOrder, budget};
use crate::pvec::{CopyStats, PVec};
use crate::slots::Numbers;
use crate::sssp::{UpdateMode, UpdatePolicy};
use crate::symbols::{Handle, NamesView};
use crate::version::{VersionId, VersionMeta};

/// Net flows from one node to its neighbors, sorted by neighbor handle, all nonzero.
type FlowBucket = Arc<[(Handle, i128)]>;

/// Counters describing how one [`MaxFlow`] version was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FlowStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Distinct logical edges changed on those commits (any kind).
    pub changed_edges: u64,
    /// Adjacency entries examined: reading adjacency lists, residual searches (Dinic levels,
    /// cut reuse, rerouting) and every entry the blocking-flow DFS tests.
    pub scanned_edges: u64,
    /// Dinic phases (BFS level graphs), including the final one that proves maximality.
    pub phases: u64,
    /// Augmenting paths along which flow was pushed (including rerouting paths).
    pub augmenting_paths: u64,
    /// Node pairs whose flow exceeded a reduced capacity and was cut back (dynamic policy).
    pub repaired_pairs: u64,
    /// Whether the previous minimum cut proved maximality after a local search from the new
    /// residual arcs, so that no Dinic phase ran. Removals and decreases allow that if they
    /// neither cut the flow nor close a residual arc within the source side (dynamic policy).
    pub reused_cut: bool,
    /// Trie nodes newly allocated by the update: copies of shared nodes and new nodes, a grown
    /// root included (incremental only; every other block is shared with the previous index).
    pub copied_blocks: u64,
}

impl FlowStats {
    fn new(mode: UpdateMode) -> Self {
        FlowStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_edges: 0,
            scanned_edges: 0,
            phases: 0,
            augmenting_paths: 0,
            repaired_pairs: 0,
            reused_cut: false,
            copied_blocks: 0,
        }
    }
}

struct FlowInner {
    snapshot: Snapshot,
    policy: UpdatePolicy,
    source: Handle,
    sink: Handle,
    flows: PVec<Option<FlowBucket>>,
    value: u128,
    /// Source side of the minimal minimum cut: a persistent set of handles, so that versions
    /// whose cut grew share every untouched block.
    side: PVec<Option<()>>,
    stats: Arc<FlowStats>,
}

/// Immutable maximum-flow index of one version, from one source to one sink. Cloning is
/// `O(1)`.
///
/// ```
/// use chronograph_core::{Graph, MaxFlow, UpdateMode};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["s", "a", "b", "t"])?;
/// g.add_edges([("s", "a", 3), ("s", "b", 2), ("a", "t", 2), ("b", "t", 3), ("a", "b", 1)])?;
/// let v1 = MaxFlow::build(&g.commit("network"), "s", "t")?;
/// assert_eq!(v1.value(), 5);
/// g.set_weight("a", "t", 4)?;
/// let v2 = v1.at(&g.commit("wider link"))?;
/// assert_eq!((v2.value(), v2.mode()), (5, UpdateMode::Incremental));
/// let cut: Vec<String> = v2.source_side().iter().map(|s| s.to_string()).collect();
/// assert_eq!(cut, ["s"]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone)]
pub struct MaxFlow {
    inner: Arc<FlowInner>,
}

impl fmt::Debug for MaxFlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MaxFlow")
            .field("source", &self.source())
            .field("sink", &self.sink())
            .field("version_id", &self.version_id())
            .field("value", &self.inner.value)
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.policy)
            .finish()
    }
}

#[inline]
fn canonical(x: Handle, y: Handle) -> ((Handle, Handle), i128) {
    if x < y { ((x, y), 1) } else { ((y, x), -1) }
}

/// Net flows of one update: an overlay of changed pairs on the previous index's buckets.
struct Flows<'a> {
    base: &'a PVec<Option<FlowBucket>>,
    overlay: HashMap<(Handle, Handle), i128>,
}

impl Flows<'_> {
    /// Net flow from `x` to `y`.
    fn get(&self, x: Handle, y: Handle) -> i128 {
        let (key, sign) = canonical(x, y);
        let v = match self.overlay.get(&key) {
            Some(&v) => v,
            None => self
                .base
                .get(key.0 as usize)
                .and_then(Option::as_ref)
                .and_then(|b| b.binary_search_by_key(&key.1, |e| e.0).ok().map(|i| b[i].1))
                .unwrap_or(0),
        };
        sign * v
    }

    fn set(&mut self, x: Handle, y: Handle, v: i128) {
        let (key, sign) = canonical(x, y);
        self.overlay.insert(key, sign * v);
    }

    fn add(&mut self, x: Handle, y: Handle, delta: i128) {
        let v = self.get(x, y) + delta;
        self.set(x, y, v);
    }

    /// Writes every changed pair into persistent buckets (both endpoints), dropping zeros;
    /// `removed` nodes lose their bucket.
    fn commit(self, removed: &[Handle], copies: &mut CopyStats) -> PVec<Option<FlowBucket>> {
        let ticker = Ticker::new();
        let mut per_node: BTreeMap<Handle, Vec<(Handle, i128)>> = BTreeMap::new();
        for (&(a, b), &v) in &self.overlay {
            ticker.tick();
            per_node.entry(a).or_default().push((b, v));
            per_node.entry(b).or_default().push((a, -v));
        }
        let mut out = self.base.clone();
        for (node, mut changes) in per_node {
            changes.sort_unstable();
            let mut merged: BTreeMap<Handle, i128> = self
                .base
                .get(node as usize)
                .and_then(Option::as_ref)
                .map(|b| b.iter().copied().collect())
                .unwrap_or_default();
            for (other, v) in changes {
                ticker.tick();
                if v == 0 {
                    merged.remove(&other);
                } else {
                    merged.insert(other, v);
                }
            }
            let bucket =
                (!merged.is_empty()).then(|| merged.into_iter().collect::<Vec<_>>().into());
            out.set(node as usize, bucket, copies);
        }
        for &h in removed {
            out.set(h as usize, None, copies);
        }
        out
    }
}

/// Signals that an update exceeded its search budget.
struct OverBudget;

/// A pair `x → y` whose capacity fell, both directions of an undirected edge listed.
#[derive(Clone, Copy)]
struct Reduction {
    x: Handle,
    y: Handle,
    before: u64,
    after: u64,
}

/// Outcome of the search from the residual arcs that leave the previous source side.
enum Reuse {
    /// The search missed the sink: the previous flow is still maximum and the source side grows
    /// by these nodes.
    Grown(Vec<Handle>),
    /// The search reached the sink: an augmenting path exists.
    Sink,
    /// The search spent its budget before either.
    Exhausted,
}

/// Residual-graph searches and Dinic phases over one version.
struct Solver<'a> {
    state: &'a GraphState,
    names: NamesView,
    directed: bool,
    source: Handle,
    sink: Handle,
    flows: Flows<'a>,
    /// Per node: neighbors with the capacity of the arc towards them, computed once.
    forward: HashMap<Handle, Arc<[(Handle, u64)]>>,
    /// Per node: neighbors with the capacity of the arc from them.
    backward: HashMap<Handle, Arc<[(Handle, u64)]>>,
    /// Nodes removed by the update: their flows are cut and they need no conservation.
    removed: HashSet<Handle>,
    stats: FlowStats,
    budget: u64,
    ticker: Ticker,
}

const UNSEEN: u32 = u32::MAX;

impl<'a> Solver<'a> {
    fn new(
        snapshot: &'a Snapshot,
        (source, sink): (Handle, Handle),
        base: &'a PVec<Option<FlowBucket>>,
        removed: &[Handle],
        stats: FlowStats,
        budget: u64,
    ) -> Self {
        Solver {
            state: snapshot.state(),
            names: snapshot.names(),
            directed: snapshot.is_directed(),
            source,
            sink,
            flows: Flows {
                base,
                overlay: HashMap::new(),
            },
            forward: HashMap::new(),
            backward: HashMap::new(),
            removed: removed.iter().copied().collect(),
            stats,
            budget,
            ticker: Ticker::new(),
        }
    }

    /// Counts `entries` adjacency entries that the caller examines next. If they do not fit in the
    /// budget, they are not counted and must not be examined.
    fn charge(&mut self, entries: usize) -> std::result::Result<(), OverBudget> {
        let total = self.stats.scanned_edges.saturating_add(entries as u64);
        if total > self.budget {
            return Err(OverBudget);
        }
        self.stats.scanned_edges = total;
        Ok(())
    }

    /// `(neighbor, capacity)` of the arcs leaving `x` (forward) or entering `x` (backward),
    /// with zero capacity for neighbors linked only the other way (their flow can be undone).
    fn arcs(
        &mut self,
        x: Handle,
        forward: bool,
    ) -> std::result::Result<Arc<[(Handle, u64)]>, OverBudget> {
        self.ticker.tick();
        let cache = if forward {
            &self.forward
        } else {
            &self.backward
        };
        if let Some(a) = cache.get(&x) {
            return Ok(a.clone());
        }
        let state = self.state;
        let (same, other) = if !self.directed {
            (state.out(x), Neighbors::EMPTY)
        } else if forward {
            (state.out(x), state.inc(x))
        } else {
            (state.inc(x), state.out(x))
        };
        self.charge(same.len() + other.len())?;
        let mut list: Vec<(Handle, u64)> = same
            .iter()
            .filter(|a| a.node != x)
            .map(|a| (a.node, a.weight()))
            .collect();
        for a in other {
            if a.node != x && bucket_find(same, a.node, &self.names).is_err() {
                list.push((a.node, 0));
            }
        }
        let list: Arc<[(Handle, u64)]> = list.into();
        let cache = if forward {
            &mut self.forward
        } else {
            &mut self.backward
        };
        cache.insert(x, list.clone());
        Ok(list)
    }

    /// Residual capacity of `x → y` given the capacity of that arc.
    #[inline]
    fn residual(&self, x: Handle, y: Handle, cap: u64) -> i128 {
        i128::from(cap) - self.flows.get(x, y)
    }

    /// BFS levels from the source; `true` if the sink is reachable. `touched` lists the nodes
    /// whose level was set (the source side when the sink is unreachable).
    fn levels(
        &mut self,
        level: &mut Numbers,
        touched: &mut Vec<Handle>,
    ) -> std::result::Result<bool, OverBudget> {
        for &h in touched.iter() {
            level.set(h, UNSEEN);
        }
        touched.clear();
        self.stats.phases += 1;
        level.set(self.source, 0);
        touched.push(self.source);
        let mut queue = VecDeque::from([self.source]);
        while let Some(x) = queue.pop_front() {
            let lx = level.get(x);
            let arcs = self.arcs(x, true)?;
            self.charge(arcs.len())?;
            for &(y, cap) in arcs.iter() {
                if level.get(y) == UNSEEN && self.residual(x, y, cap) > 0 {
                    level.set(y, lx + 1);
                    touched.push(y);
                    queue.push_back(y);
                }
            }
        }
        Ok(level.get(self.sink) != UNSEEN)
    }

    /// Pushes the bottleneck amount along `path` (forward orientation), at most `limit`.
    fn augment(&mut self, path: &[(Handle, u64)], limit: i128) -> i128 {
        self.ticker.tick_by(1 + path.len() / 8);
        let mut b = limit;
        for w in path.windows(2) {
            b = b.min(self.residual(w[0].0, w[1].0, w[1].1));
        }
        for w in path.windows(2) {
            self.flows.add(w[0].0, w[1].0, b);
        }
        self.stats.augmenting_paths += 1;
        b
    }

    /// One blocking flow on the current level graph (iterative DFS with current-arc pointers).
    fn blocking_flow(&mut self, level: &mut Numbers) -> std::result::Result<(), OverBudget> {
        let mut next: HashMap<Handle, usize> = HashMap::new();
        // Path entries: (node, capacity of the arc into it from its predecessor).
        let mut path: Vec<(Handle, u64)> = vec![(self.source, 0)];
        while let Some(&(x, _)) = path.last() {
            if x == self.sink {
                self.augment(&path, i128::MAX);
                path.truncate(1);
                continue;
            }
            let arcs = self.arcs(x, true)?;
            let i = next.entry(x).or_insert(0);
            let mut advanced = false;
            while *i < arcs.len() {
                // Every entry tested counts, cached lists included: after each augmentation the
                // search restarts at the source and re-reads the current arcs of the path.
                self.stats.scanned_edges += 1;
                let (y, cap) = arcs[*i];
                if level.get(y) == level.get(x).wrapping_add(1)
                    && level.get(y) != UNSEEN
                    && self.residual(x, y, cap) > 0
                {
                    path.push((y, cap));
                    advanced = true;
                    break;
                }
                *i += 1;
            }
            if !advanced {
                // Dead end: no augmenting path continues through x in this phase.
                level.set(x, UNSEEN);
                path.pop();
                if let Some(&(p, _)) = path.last() {
                    *next.entry(p).or_insert(0) += 1;
                }
            }
        }
        Ok(())
    }

    /// Dinic until the sink is unreachable; returns the source side of the minimal cut.
    fn maximize(&mut self) -> std::result::Result<Vec<Handle>, OverBudget> {
        let mut touched = Vec::new();
        let mut level = Numbers::new(self.state, UNSEEN);
        while self.levels(&mut level, &mut touched)? {
            self.blocking_flow(&mut level)?;
        }
        touched.sort_unstable();
        Ok(touched)
    }

    /// BFS along residual arcs from `start` (forward) or against them (backward, finding a
    /// residual path that ends at `start`) to the first node accepted by `goal`. Returns the
    /// path in forward orientation with the capacity of each arc into the next node.
    fn find_path(
        &mut self,
        start: Handle,
        forward: bool,
        goal: impl Fn(Handle) -> bool,
    ) -> std::result::Result<Option<Vec<(Handle, u64)>>, OverBudget> {
        let mut parent: HashMap<Handle, (Handle, u64)> = HashMap::new();
        let mut seen = HashSet::from([start]);
        let mut queue = VecDeque::from([start]);
        let mut found = None;
        'search: while let Some(x) = queue.pop_front() {
            let arcs = self.arcs(x, forward)?;
            for &(y, cap) in arcs.iter() {
                // Every entry tested counts, those of cached lists included: repairs run one
                // search per rerouted path and must stay within the update's budget.
                self.charge(1)?;
                // Forward: arc x → y with capacity cap. Backward: arc y → x with capacity cap.
                let r = if forward {
                    self.residual(x, y, cap)
                } else {
                    self.residual(y, x, cap)
                };
                if r > 0 && seen.insert(y) {
                    parent.insert(y, (x, cap));
                    if goal(y) {
                        found = Some(y);
                        break 'search;
                    }
                    queue.push_back(y);
                }
            }
        }
        let Some(end) = found else {
            return Ok(None);
        };
        // Walk back to `start`; `nodes[i]` reached `nodes[i + 1]` through an arc of `caps[i]`.
        let mut nodes = vec![end];
        let mut caps = Vec::new();
        let mut cur = end;
        while cur != start {
            let (p, cap) = parent[&cur];
            nodes.push(p);
            caps.push(cap);
            cur = p;
        }
        // Collected from `end` back to `start`: for a forward search that is the reversed path;
        // for a backward search it is already in arc direction (end → ... → start).
        if forward {
            nodes.reverse();
            caps.reverse();
        }
        let into = std::iter::once(0).chain(caps);
        Ok(Some(nodes.into_iter().zip(into).collect()))
    }

    /// Whether the previous flow stays feasible under `reductions` (no pair carries more than its
    /// new capacity) and the source still reaches every remaining node of its source side `side`
    /// (no residual arc from a node of it to a remaining one closes).
    fn keeps_cut(&self, side: &PVec<Option<()>>, reductions: &[Reduction]) -> bool {
        let on_side = |h: Handle| side.get(h as usize).is_some();
        reductions.iter().all(|r| {
            let after = self.residual(r.x, r.y, r.after);
            let closes = after == 0 && self.residual(r.x, r.y, r.before) > 0;
            let within = on_side(r.x) && on_side(r.y) && !self.removed.contains(&r.y);
            after >= 0 && !(closes && within)
        })
    }

    /// Cuts the flow on every reduced pair back to its new capacity, then restores conservation
    /// along residual paths. Cutting every pair first lets the imbalances of one node cancel (a
    /// path whose arcs were all removed leaves none), and by flow decomposition every remaining
    /// surplus has a residual path to a deficit or a terminal, and every remaining deficit one from
    /// a terminal. `Ok(false)` if an imbalance finds no such path.
    fn repair(
        &mut self,
        reductions: &[Reduction],
        order: &IdOrder,
    ) -> std::result::Result<bool, OverBudget> {
        let (s, t) = (self.source, self.sink);
        // Net imbalance per node: positive when it now receives more than it sends.
        let mut imbalance: BTreeMap<Handle, i128> = BTreeMap::new();
        for &Reduction { x, y, after, .. } in reductions {
            let excess = self.flows.get(x, y) - i128::from(after);
            if excess <= 0 {
                continue;
            }
            self.stats.repaired_pairs += 1;
            self.flows.add(x, y, -excess);
            *imbalance.entry(x).or_default() += excess;
            *imbalance.entry(y).or_default() -= excess;
        }
        // Terminals and removed nodes need no conservation.
        let removed = &self.removed;
        imbalance.retain(|&h, v| *v != 0 && h != s && h != t && !removed.contains(&h));
        let mut surplus: Vec<Handle> = imbalance
            .iter()
            .filter(|&(_, &v)| v > 0)
            .map(|(&h, _)| h)
            .collect();
        order.sort(&mut surplus);
        for x in surplus {
            while imbalance[&x] > 0 {
                let open =
                    |h: Handle| h == s || h == t || imbalance.get(&h).is_some_and(|&v| v < 0);
                let Some(path) = self.find_path(x, true, open)? else {
                    return Ok(false);
                };
                let end = path.last().expect("nonempty path").0;
                let mut limit = imbalance[&x];
                if end != s && end != t {
                    limit = limit.min(-imbalance[&end]);
                    let pushed = self.augment(&path, limit);
                    *imbalance.get_mut(&end).expect("a deficit") += pushed;
                    *imbalance.get_mut(&x).expect("a surplus") -= pushed;
                } else {
                    let pushed = self.augment(&path, limit);
                    *imbalance.get_mut(&x).expect("a surplus") -= pushed;
                }
            }
        }
        let mut deficit: Vec<Handle> = imbalance
            .iter()
            .filter(|&(_, &v)| v < 0)
            .map(|(&h, _)| h)
            .collect();
        order.sort(&mut deficit);
        for y in deficit {
            while imbalance[&y] < 0 {
                let Some(path) = self.find_path(y, false, |h| h == s || h == t)? else {
                    return Ok(false);
                };
                let pulled = self.augment(&path, -imbalance[&y]);
                *imbalance.get_mut(&y).expect("a deficit") += pulled;
            }
        }
        Ok(true)
    }

    /// Net flow out of the source, which repairs can leave negative (flow that went round from the
    /// sink to the source is all that is left).
    fn value(&self) -> i128 {
        let s = self.source;
        let mut total: i128 = 0;
        let mut seen = HashSet::new();
        for (&(a, b), &v) in &self.flows.overlay {
            if a == s {
                total += v;
                seen.insert(b);
            } else if b == s {
                total -= v;
                seen.insert(a);
            }
        }
        if let Some(bucket) = self.flows.base.get(s as usize).and_then(Option::as_ref) {
            for &(other, v) in bucket.iter() {
                if !seen.contains(&other) {
                    total += v;
                }
            }
        }
        total
    }
}

impl MaxFlow {
    /// Builds the index (mode `Build`) with the conservative policy. `NodeNotFound` for an
    /// unknown terminal, `InvalidArgument` if source and sink are the same node.
    pub fn build(snapshot: &Snapshot, source: &str, sink: &str) -> Result<Self> {
        Self::build_with(snapshot, source, sink, UpdatePolicy::default())
    }

    /// Builds the index (mode `Build`) with an explicit update policy.
    pub fn build_with(
        snapshot: &Snapshot,
        source: &str,
        sink: &str,
        policy: UpdatePolicy,
    ) -> Result<Self> {
        let (s, t) = (snapshot.resolve(source)?, snapshot.resolve(sink)?);
        if s == t {
            return Err(Error::InvalidArgument(
                "source and sink must be different nodes".into(),
            ));
        }
        let empty = PVec::new();
        let solver = Solver::new(
            snapshot,
            (s, t),
            &empty,
            &[],
            FlowStats::new(UpdateMode::Build),
            u64::MAX,
        );
        Ok(Self::finish(snapshot, policy, solver, &[], &PVec::new()))
    }

    /// Runs Dinic to maximality from the solver's current flow (without a budget) and builds
    /// the index; `removed` nodes lose their flow buckets, and the source side shares the blocks
    /// of the previous one, `before`, in which nothing changes.
    fn finish(
        snapshot: &Snapshot,
        policy: UpdatePolicy,
        mut solver: Solver<'_>,
        removed: &[Handle],
        before: &PVec<Option<()>>,
    ) -> Self {
        solver.budget = u64::MAX;
        let nothing_left = solver.value() <= 0;
        let mut reached = match solver.maximize() {
            Ok(side) => side,
            Err(OverBudget) => unreachable!("Dinic phases run without a budget"),
        };
        let value = u128::try_from(solver.value()).expect("a maximum flow leaves the source");
        if solver.stats.mode == UpdateMode::Incremental && nothing_left && value > 0 {
            solver.stats.mode = UpdateMode::Rebuild;
            solver.stats.reason = Some(
                "removals or decreases cut the whole previous flow and the source still reaches \
                 the sink: solved from zero"
                    .into(),
            );
        }
        let mut copies = CopyStats::default();
        let mut side = before.clone();
        reached.sort_unstable();
        for (h, _) in before.iter() {
            if reached.binary_search(&(h as Handle)).is_err() {
                side.set(h, None, &mut copies);
            }
        }
        for h in reached {
            if before.get(h as usize).is_none() {
                side.set(h as usize, Some(()), &mut copies);
            }
        }
        let (s, t) = (solver.source, solver.sink);
        let mut stats = solver.stats;
        let flows = solver.flows.commit(removed, &mut copies);
        stats.copied_blocks = if stats.mode == UpdateMode::Incremental {
            copies.copied + copies.created
        } else {
            0
        };
        MaxFlow {
            inner: Arc::new(FlowInner {
                snapshot: snapshot.clone(),
                policy,
                source: s,
                sink: t,
                flows,
                value,
                side,
                stats: Arc::new(stats),
            }),
        }
    }

    /// A fresh solve on `target`; `stats` keeps the work of an abandoned incremental attempt and
    /// the solve adds its own.
    fn rebuild(&self, target: &Snapshot, mut stats: FlowStats, reason: String) -> Result<Self> {
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        stats.reused_cut = false;
        let empty = PVec::new();
        let solver = Solver::new(
            target,
            (self.inner.source, self.inner.sink),
            &empty,
            &[],
            stats,
            u64::MAX,
        );
        let nothing = PVec::new();
        Ok(Self::finish(
            target,
            self.inner.policy,
            solver,
            &[],
            &nothing,
        ))
    }

    /// Update policy (see [`UpdatePolicy`] and the module documentation).
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.policy
    }

    /// The same index with another update policy for future [`MaxFlow::at`] calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        let inner = &self.inner;
        MaxFlow {
            inner: Arc::new(FlowInner {
                snapshot: inner.snapshot.clone(),
                policy,
                source: inner.source,
                sink: inner.sink,
                flows: inner.flows.clone(),
                value: inner.value,
                side: inner.side.clone(),
                stats: inner.stats.clone(),
            }),
        }
    }

    /// Extends the previous source side `side`, all of which the source still reaches under the
    /// previous flow ([`Solver::keeps_cut`]): it can only grow, by the nodes reachable from the
    /// new residual arcs that leave it (`increased` lists every arc whose capacity grew, both
    /// directions for undirected edges). Returns those nodes when the search misses the sink (no
    /// augmenting path exists, so the previous flow is still maximum). The search stops when it
    /// reaches the sink or when the solver's budget is spent.
    fn extend(
        solver: &mut Solver<'_>,
        side: &PVec<Option<()>>,
        increased: &[(Handle, Handle)],
    ) -> Reuse {
        let in_side = |h: Handle| side.get(h as usize).is_some();
        let t = solver.sink;
        // An arc from S to outside S had no residual capacity; after the increase it has.
        let mut grown = Vec::new();
        let mut seen = HashSet::new();
        for &(x, y) in increased {
            if in_side(x) && !in_side(y) && seen.insert(y) {
                grown.push(y);
            }
        }
        let mut i = 0;
        while i < grown.len() {
            let x = grown[i];
            i += 1;
            if x == t {
                return Reuse::Sink;
            }
            let Ok(arcs) = solver.arcs(x, true) else {
                return Reuse::Exhausted;
            };
            if solver.charge(arcs.len()).is_err() {
                return Reuse::Exhausted;
            }
            for &(y, cap) in arcs.iter() {
                if !in_side(y) && !seen.contains(&y) && solver.residual(x, y, cap) > 0 {
                    seen.insert(y);
                    grown.push(y);
                }
            }
        }
        Reuse::Grown(grown)
    }

    /// Budget of the cut-reuse search when the previous flow is 0: an eighth of the entries a
    /// level search over the old source side (`side_len` nodes) is expected to examine, at least
    /// 4096. A level search reads and tests both adjacency lists of each node it reaches: about
    /// `4m / n` entries per node. This is an estimate from the average degree: the next level
    /// search can be smaller.
    fn zero_flow_budget(side_len: usize, state: &GraphState) -> u64 {
        let nodes = state.node_count().max(1) as u128;
        let estimate = side_len as u128 * state.edge_count as u128 / (2 * nodes);
        budget(usize::try_from(estimate).unwrap_or(usize::MAX), 4096)
    }

    /// What the first commit on `path` that removes something or lowers a capacity does
    /// (conservative).
    fn first_reduction(path: &[&VersionMeta], target: &Snapshot) -> Option<String> {
        let lower = |before, after| after < before;
        path.iter()
            .find_map(|meta| first_loss(meta, target, lower, ["capacity", "lowered"]))
    }

    /// Index for `target` (same version or a strict descendant). Same error contract as
    /// [`crate::ShortestPaths::at`], with `SourceMissing` / `SinkMissing` if a terminal was
    /// removed; reductions are handled as described by the index's [`UpdatePolicy`].
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        let me = &self.inner.snapshot;
        let Some(path) = me.path_to(target)? else {
            return Ok(self.clone());
        };
        let state = target.state();
        if !state.contains(self.inner.source) {
            return Err(Error::SourceMissing(self.source().to_string()));
        }
        if !state.contains(self.inner.sink) {
            return Err(Error::SinkMissing(self.sink().to_string()));
        }
        let mut stats = FlowStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        let (nodes, edges) = compose(&path);
        stats.changed_edges = edges.len() as u64;
        let directed = target.is_directed();
        let mut increased = Vec::new();
        for (&(u, v), &(b, a)) in &edges {
            if u != v && a.unwrap_or(0) > b.unwrap_or(0) {
                increased.push((u, v));
                if !directed {
                    increased.push((v, u));
                }
            }
        }
        // The search from these arcs, and with it the stats, follow their order.
        let order = IdOrder::new(target, edges.len());
        order.sort_arcs(&mut increased);
        let mut reductions = Vec::new();
        let mut removed = Vec::new();
        match self.inner.policy {
            UpdatePolicy::Conservative => {
                if let Some(reason) = Self::first_reduction(&path, target) {
                    return self.rebuild(target, stats, reason);
                }
            }
            UpdatePolicy::Dynamic => {
                removed = nodes
                    .into_iter()
                    .filter(|&(_, (before, after))| before && !after)
                    .map(|(h, _)| h)
                    .collect();
                let changed = edges
                    .into_iter()
                    .map(|((u, v), (b, a))| (u, v, b.unwrap_or(0), a.unwrap_or(0)));
                for (x, y, before, after) in changed {
                    if x == y || after >= before {
                        continue;
                    }
                    let r = Reduction {
                        x,
                        y,
                        before,
                        after,
                    };
                    reductions.push(r);
                    if !directed {
                        reductions.push(Reduction { x: y, y: x, ..r });
                    }
                }
            }
        }
        let budget = budget((state.node_count() + 2 * state.edge_count) * 4, 4096);
        let inner = &self.inner;
        let terminals = (inner.source, inner.sink);
        let mut solver = Solver::new(target, terminals, &inner.flows, &removed, stats, budget);
        // A zero flow leaves nothing to continue from: once the sink is reachable, the update is a
        // solve from zero, and so is computing the source side anew.
        let zero = inner.value == 0;
        if solver.keeps_cut(&inner.side, &reductions) {
            // The search of a zero flow gets a budget small against that solve (an estimated
            // eighth of a level search over the old source side), and the index rebuilds as soon as the search
            // reaches the sink or spends the budget.
            if zero {
                let limit = Self::zero_flow_budget(inner.side.len(), state);
                solver.budget = solver.stats.scanned_edges.saturating_add(limit);
            }
            let reuse = Self::extend(&mut solver, &inner.side, &increased);
            solver.budget = budget;
            match reuse {
                Reuse::Grown(grown) => {
                    let mut stats = solver.stats;
                    stats.reused_cut = true;
                    // The cut grows in place: only the trie paths to the new members are copied.
                    let mut side = inner.side.clone();
                    let mut copies = CopyStats::default();
                    for &h in &removed {
                        side.set(h as usize, None, &mut copies);
                    }
                    for h in grown {
                        side.set(h as usize, Some(()), &mut copies);
                    }
                    stats.copied_blocks += copies.copied + copies.created;
                    return Ok(MaxFlow {
                        inner: Arc::new(FlowInner {
                            snapshot: target.clone(),
                            policy: inner.policy,
                            source: inner.source,
                            sink: inner.sink,
                            flows: inner.flows.clone(),
                            value: inner.value,
                            side,
                            stats: Arc::new(stats),
                        }),
                    });
                }
                Reuse::Sink if zero => {
                    return self.rebuild(
                        target,
                        solver.stats,
                        "the previous flow was 0 and the source now reaches the sink: solved \
                         from zero"
                            .into(),
                    );
                }
                Reuse::Exhausted => {
                    return self.rebuild(
                        target,
                        solver.stats,
                        "the previous flow was 0 and the search for new paths from the source \
                         side exceeded its budget: solved from zero"
                            .into(),
                    );
                }
                // The sink is reachable: Dinic continues from the previous flow, reusing the
                // adjacency lists read so far.
                Reuse::Sink => {
                    let side = &inner.side;
                    return Ok(Self::finish(target, inner.policy, solver, &removed, side));
                }
            }
        }
        if zero {
            return self.rebuild(
                target,
                solver.stats,
                "the previous flow was 0 and removals or decreases may have cut nodes off the \
                 source side: solved from zero"
                    .into(),
            );
        }
        // A failed repair rebuilds with the work it already did in the stats.
        match solver.repair(&reductions, &order) {
            Ok(true) => {}
            Ok(false) => {
                return self.rebuild(
                    target,
                    solver.stats,
                    "a flow repair found no residual path for the excess it created".into(),
                );
            }
            Err(OverBudget) => {
                return self.rebuild(
                    target,
                    solver.stats,
                    "flow repairs searched more than four times the graph".into(),
                );
            }
        }
        Ok(Self::finish(
            target,
            inner.policy,
            solver,
            &removed,
            &inner.side,
        ))
    }

    /// Value of a maximum flow from the source to the sink.
    pub fn value(&self) -> u128 {
        self.inner.value
    }

    /// Source side of the minimal minimum cut (nodes reachable from the source in the residual
    /// graph of a maximum flow), sorted by ID. The same for every maximum flow.
    pub fn source_side(&self) -> Vec<Arc<str>> {
        let names = self.inner.snapshot.names();
        let mut out: Vec<Arc<str>> = self
            .inner
            .side
            .iter()
            .map(|(h, _)| names.arc(h as Handle))
            .collect();
        cancel::sort(&mut out);
        out
    }

    /// Whether `node` lies on the source side of the minimal minimum cut. `NodeNotFound` if
    /// missing. `O(log n)`.
    pub fn on_source_side(&self, node: &str) -> Result<bool> {
        let h = self.inner.snapshot.resolve(node)?;
        Ok(self.inner.side.get(h as usize).is_some())
    }

    /// Edges of the minimal minimum cut as `(source-side endpoint, sink-side endpoint,
    /// capacity)`, sorted; their capacities add up to [`MaxFlow::value`]. On a directed graph
    /// these are the arcs leaving the source side.
    pub fn cut_edges(&self) -> Vec<(Arc<str>, Arc<str>, u64)> {
        let names = self.inner.snapshot.names();
        let state = self.inner.snapshot.state();
        let side = &self.inner.side;
        let mut out = Vec::new();
        for (h, _) in side.iter() {
            let h = h as Handle;
            for a in state.out(h) {
                if a.node != h && side.get(a.node as usize).is_none() {
                    out.push((names.arc(h), names.arc(a.node), a.weight()));
                }
            }
        }
        cancel::sort(&mut out);
        out
    }

    /// The maximum flow that the index holds: `(tail, head, amount)` for every edge with a net
    /// flow, in the direction of the flow (also on an undirected edge), sorted by ID. Of two
    /// opposite arcs at most one carries something, and self-loops carry nothing. At every node
    /// except the source and the sink as much arrives as leaves; [`MaxFlow::value`] is what
    /// leaves the source less what arrives there.
    ///
    /// A graph can have several maximum flows. An index that [`MaxFlow::at`] has moved may hold
    /// another one than an index built for the same version, and it may send flow round in a
    /// circle; the value and the cut are the same. Computed on request, by reading the whole flow.
    pub fn flow(&self) -> Vec<(Arc<str>, Arc<str>, u64)> {
        let names = self.inner.snapshot.names();
        let ticker = Ticker::new();
        let mut out = Vec::new();
        for (x, bucket) in self.inner.flows.iter() {
            ticker.tick();
            for &(y, net) in bucket.iter().flat_map(|b| b.iter()) {
                if net > 0 {
                    let amount = u64::try_from(net).expect("a net flow is at most the capacity");
                    out.push((names.arc(x as Handle), names.arc(y), amount));
                }
            }
        }
        cancel::sort(&mut out);
        out
    }

    /// The nodes that change sides of the minimal minimum cut from `self` to `other`: `(node,
    /// old, new)` with the answers of [`MaxFlow::on_source_side`], for the nodes of both
    /// versions, sorted by ID. The indexes may describe any two versions of one lineage (siblings
    /// included; `UnrelatedLineage` otherwise) and must have the same source (`SourceMismatch`)
    /// and sink (`IndexMismatch`). Cost: the regions of the source side's trie that the indexes
    /// do not share (all of it when one was rebuilt).
    pub fn diff(&self, other: &MaxFlow) -> Result<Vec<ValueChange<bool>>> {
        let (a, b) = (&self.inner, &other.inner);
        if !a.snapshot.same_lineage(&b.snapshot) {
            return Err(Error::UnrelatedLineage);
        }
        if a.source != b.source {
            return Err(Error::SourceMismatch {
                left: self.source().to_string(),
                right: other.source().to_string(),
            });
        }
        if a.sink != b.sink {
            return Err(Error::IndexMismatch(format!(
                "different sinks ({:?} vs {:?})",
                self.sink(),
                other.sink()
            )));
        }
        changed_values((&a.snapshot, &a.side), (&b.snapshot, &b.side), |s| {
            s.is_some()
        })
    }

    /// Source node ID.
    pub fn source(&self) -> Arc<str> {
        self.inner.snapshot.names().arc(self.inner.source)
    }

    /// Sink node ID.
    pub fn sink(&self) -> Arc<str> {
        self.inner.snapshot.names().arc(self.inner.sink)
    }

    /// Version this index describes.
    pub fn version_id(&self) -> VersionId {
        self.inner.snapshot.version_id()
    }

    /// Snapshot this index describes.
    pub fn snapshot(&self) -> &Snapshot {
        &self.inner.snapshot
    }

    /// How this index was produced.
    pub fn mode(&self) -> UpdateMode {
        self.inner.stats.mode
    }

    /// Work counters of the operation that produced this index.
    pub fn stats(&self) -> &FlowStats {
        &self.inner.stats
    }

    /// `(leaves, leaves shared with other)` of the source-side set (tests).
    #[cfg(test)]
    pub(crate) fn side_sharing(&self, other: &MaxFlow) -> (u64, u64) {
        self.inner.side.leaf_sharing(&other.inner.side)
    }

    /// Checks that the stored flow is feasible, conserved and maximal for the indexed version
    /// (tests).
    #[cfg(test)]
    pub(crate) fn check_flow(&self) -> std::result::Result<(), String> {
        let snap = &self.inner.snapshot;
        let state = snap.state();
        let names = snap.names();
        let mut net: HashMap<Handle, i128> = HashMap::new();
        for (h, bucket) in self.inner.flows.iter() {
            let h = h as Handle;
            let Some(bucket) = bucket else { continue };
            for &(y, f) in bucket.iter() {
                if !state.contains(h) || !state.contains(y) {
                    return Err(format!("flow on a missing node pair {h} {y}"));
                }
                let cap_xy = state.edge_weight(h, y, &names).map_or(0, i128::from);
                let cap_yx = state.edge_weight(y, h, &names).map_or(0, i128::from);
                if f > cap_xy || -f > cap_yx {
                    return Err(format!("flow {f} on {h}->{y} exceeds capacity"));
                }
                *net.entry(h).or_default() += f;
            }
        }
        for (&h, &f) in &net {
            if h != self.inner.source && h != self.inner.sink && f != 0 {
                return Err(format!("conservation violated at {h}: {f}"));
            }
        }
        let out_of_source = net.get(&self.inner.source).copied().unwrap_or(0);
        if out_of_source != self.inner.value as i128 {
            return Err("stored value differs from the flow".into());
        }
        let cut: u128 = self.cut_edges().iter().map(|e| u128::from(e.2)).sum();
        if cut != self.inner.value {
            return Err(format!(
                "cut capacity {cut} differs from value {}",
                self.inner.value
            ));
        }
        Ok(())
    }
}

/// Builds a [`MaxFlow`] index with the conservative policy (same as [`MaxFlow::build`]).
pub fn max_flow(snapshot: &Snapshot, source: &str, sink: &str) -> Result<MaxFlow> {
    MaxFlow::build(snapshot, source, sink)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Graph;

    #[test]
    fn a_path_is_told_in_the_direction_of_its_arcs_whichever_end_it_starts_at() {
        let mut g = Graph::directed();
        g.add_nodes(["a", "b", "c", "d"]).unwrap();
        g.add_edges([("a", "b", 5), ("b", "c", 3), ("c", "d", 9)])
            .unwrap();
        let view = g.commit("path");
        let [a, b, c, d] = ["a", "b", "c", "d"].map(|id| view.resolve(id).unwrap());
        let empty = PVec::new();
        let stats = FlowStats::new(UpdateMode::Build);
        let mut solver = Solver::new(&view, (a, d), &empty, &[], stats, u64::MAX);
        let path = vec![(a, 0), (b, 5), (c, 3), (d, 9)];
        for (start, forward, end) in [(a, true, d), (d, false, a)] {
            let found = solver.find_path(start, forward, |h| h == end);
            assert_eq!(found.ok().flatten().as_ref(), Some(&path), "{forward}");
        }
        assert_eq!(solver.augment(&path, i128::MAX), 3);
        // The other way round, only what flows by now can be taken back.
        let path = vec![(c, 0), (b, 0), (a, 0)];
        for (start, forward, end) in [(c, true, a), (a, false, c)] {
            let found = solver.find_path(start, forward, |h| h == end);
            assert_eq!(found.ok().flatten().as_ref(), Some(&path), "{forward}");
        }
    }
}

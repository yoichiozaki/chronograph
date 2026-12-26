//! Persistent minimum spanning forest of an undirected graph, maintained across versions.
//!
//! The index holds the forest that [`crate::minimum_spanning_forest`] returns: Kruskal's forest
//! for the total order of edges by weight, then smaller endpoint ID, then larger endpoint ID
//! (UTF-8 bytes). No two edges tie in that order, so the minimum spanning forest is unique and
//! every incremental result equals a fresh build: the same edges, weights and output order.
//!
//! **Representation.** Every tree of the forest is rooted. A persistent trie
//! ([`crate::pvec`]) stores, per node, its parent and the weight of the edge to it (a root is
//! its own parent), so a version shares every block its update did not rewrite with the
//! previous one. Builds run Kruskal's algorithm (`O(m log m)`) and root every tree at the
//! middle of one of its longest paths, so no node starts deeper than half the tree's diameter.
//!
//! **Updates** turn the forest of one graph into that of the next, one edge at a time:
//!
//! * A forest edge that gets cheaper keeps its place, and a non-forest edge that gets more
//!   expensive or disappears changes nothing: `O(log n)`.
//! * **Cycle rule.** An inserted edge `{u, v}`, or a non-forest edge that gets cheaper, is
//!   compared with the heaviest edge on the tree path between `u` and `v`. The path is found by
//!   climbing parent links from both endpoints alternately until the climbs meet, so a path of
//!   `ℓ` edges costs `O(ℓ)` link reads (each a trie lookup). If the new edge is lighter it takes
//!   that edge's place: the subtree it cut off is re-rooted at its endpoint along the path just
//!   climbed and hung below the other endpoint. Climbs that end at two different roots mean
//!   the edge joins two trees: that costs `O(d_u + d_v)` for the depths `d` in the current
//!   rooting, and the shallower endpoint's tree is re-rooted below the other endpoint.
//! * **Cut rule** (dynamic policy). A forest edge that disappears or gets more expensive is
//!   cut, and the two trees it leaves are read alternately, one adjacency entry at a time, until
//!   one of them has been read completely. The entries of that side that lead to the other side
//!   are exactly the edges crossing the cut (the cut edge itself among them when it only got
//!   more expensive); the lightest one reconnects the trees, re-rooting the side that was read
//!   at its endpoint. Cost: at most twice the adjacency entries of the side with fewer entries,
//!   plus that side's depth in link writes. Cuts run before insertions and read the previous
//!   version's adjacency, which holds every edge the forest has during that phase.
//!
//! Neither rule has a polylogarithmic bound: a tree path or a cut side can hold most of the
//! graph. The link reads and writes and the adjacency entries of one update share a budget of
//! `max(4096, bound + 2m)` units (`bound`: one past the largest node handle the target's history
//! stored; `m`: its number of edges); an update that would exceed it rebuilds with a reason.
//! `Conservative` (default) rebuilds with a reason on any node or edge removal or weight
//! increase on the way; `Dynamic` repairs them with the cut rule.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::Arc;

use crate::cancel::{self, Ticker};
use crate::diff::compose;
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::pvec::{CopyStats, PVec, Slot};
use crate::sssp::{UpdateMode, UpdatePolicy, classify};
use crate::structure::WeightedEdge;
use crate::symbols::{Handle, NO_HANDLE, NamesView};
use crate::version::{VersionId, descendant_path};

/// The forest edge from a node to its parent; a root is its own parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Link {
    parent: Handle,
    weight: [u32; 2],
}

impl Link {
    fn root(h: Handle) -> Self {
        Link {
            parent: h,
            weight: [0, 0],
        }
    }

    fn to(parent: Handle, weight: u64) -> Self {
        Link {
            parent,
            weight: [weight as u32, (weight >> 32) as u32],
        }
    }

    fn weight(&self) -> u64 {
        (u64::from(self.weight[1]) << 32) | u64::from(self.weight[0])
    }
}

impl Slot for Link {
    #[inline]
    fn vacant() -> Self {
        Link {
            parent: NO_HANDLE,
            weight: [0, 0],
        }
    }

    #[inline]
    fn is_vacant(&self) -> bool {
        self.parent == NO_HANDLE
    }
}

/// Counters describing how one [`SpanningForest`] version was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SpanningForestStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Distinct logical edges changed on those commits (any kind).
    pub changed_edges: u64,
    /// Adjacency entries examined: every entry by builds and rebuilds, plus the entries the cut
    /// rule read while searching for reconnecting edges.
    pub scanned_edges: u64,
    /// Parent links read by the path searches of the cycle rule and the re-rootings, plus the
    /// links those re-rootings rewrote (incremental work only).
    pub tree_steps: u64,
    /// Edges offered to the forest by the cycle rule: inserted edges and non-forest edges that
    /// got cheaper.
    pub inserted_edges: u64,
    /// Forest edges cut because they disappeared or got more expensive (dynamic policy only).
    pub removed_edges: u64,
    /// Offered edges that replaced the heaviest edge on their tree path.
    pub swapped_edges: u64,
    /// Cuts reconnected by the lightest crossing edge.
    pub reconnected_edges: u64,
    /// Trie nodes newly allocated by the update: copies of shared nodes and new nodes, a grown
    /// root included (incremental only; every other block is shared with the previous index).
    pub copied_blocks: u64,
}

impl SpanningForestStats {
    fn new(mode: UpdateMode) -> Self {
        SpanningForestStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_edges: 0,
            scanned_edges: 0,
            tree_steps: 0,
            inserted_edges: 0,
            removed_edges: 0,
            swapped_edges: 0,
            reconnected_edges: 0,
            copied_blocks: 0,
        }
    }
}

/// An edge whose place in the forest differs between two versions: `(u, v, old weight, new
/// weight)`, `None` = not in the forest.
pub type ForestChange = (Arc<str>, Arc<str>, Option<u64>, Option<u64>);

struct ForestInner {
    snapshot: Snapshot,
    policy: UpdatePolicy,
    links: PVec<Link>,
    /// Number of forest edges (nodes that are not roots).
    edges: usize,
    /// Sum of the forest's edge weights.
    total: u128,
    stats: SpanningForestStats,
}

/// Immutable minimum-spanning-forest index of one undirected version, equal to
/// [`crate::minimum_spanning_forest`] on that version. Cloning is `O(1)`.
///
/// ```
/// use chronograph_core::{
///     Graph, SpanningForest, UpdateMode, UpdatePolicy, minimum_spanning_forest,
/// };
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c", "d"])?;
/// g.add_edges([("a", "b", 4), ("b", "c", 1), ("a", "c", 2), ("c", "d", 7)])?;
/// let v1 = SpanningForest::build_with(&g.commit("base"), UpdatePolicy::Dynamic)?;
/// assert_eq!(v1.total_weight(), 10);
/// g.add_edge("b", "d", 3)?; // lighter than c–d, the heaviest edge on the tree path b–c–d
/// let v2 = v1.at(&g.commit("shortcut"))?;
/// assert_eq!((v2.total_weight(), v2.mode()), (6, UpdateMode::Incremental));
/// assert!(v2.in_forest("b", "d")? && !v2.in_forest("c", "d")?);
/// g.remove_edge("b", "c")?; // a–b is the only edge left between {b, d} and {a, c}
/// let v3 = v2.at(&g.commit("closure"))?;
/// assert_eq!(v3.total_weight(), 9);
/// assert_eq!(v3.edges(), minimum_spanning_forest(v3.snapshot())?);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone)]
pub struct SpanningForest {
    inner: Arc<ForestInner>,
}

impl fmt::Debug for SpanningForest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpanningForest")
            .field("version_id", &self.version_id())
            .field("edge_count", &self.inner.edges)
            .field("total_weight", &self.inner.total)
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.policy)
            .finish()
    }
}

/// An edge `{a, b}` of weight `w`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Edge {
    w: u64,
    a: Handle,
    b: Handle,
}

/// The order of [`crate::minimum_spanning_forest`]: weight, then smaller endpoint ID, then
/// larger endpoint ID. Compares IDs through the lineage's rank table when it covers the
/// version (interning never changes the relative order of IDs), by their bytes otherwise.
struct EdgeOrder {
    names: NamesView,
    ranks: Option<Arc<[u32]>>,
}

impl EdgeOrder {
    fn new(snapshot: &Snapshot) -> Self {
        EdgeOrder {
            names: snapshot.names(),
            ranks: snapshot.tie_ranks(false),
        }
    }

    fn nodes(&self, a: Handle, b: Handle) -> Ordering {
        match &self.ranks {
            Some(r) => r[a as usize].cmp(&r[b as usize]),
            None => self.names.get(a).cmp(self.names.get(b)),
        }
    }

    /// The endpoints in ID order.
    fn ends(&self, e: Edge) -> (Handle, Handle) {
        if self.nodes(e.a, e.b) == Ordering::Greater {
            (e.b, e.a)
        } else {
            (e.a, e.b)
        }
    }

    /// A key with the edge order, if the rank table is available.
    fn ranked(&self, e: Edge) -> Option<(u64, u32, u32)> {
        let r = self.ranks.as_ref()?;
        let (a, b) = (r[e.a as usize], r[e.b as usize]);
        Some(if a < b { (e.w, a, b) } else { (e.w, b, a) })
    }

    fn cmp(&self, x: Edge, y: Edge) -> Ordering {
        if let (Some(kx), Some(ky)) = (self.ranked(x), self.ranked(y)) {
            return kx.cmp(&ky);
        }
        x.w.cmp(&y.w).then_with(|| {
            let ((xa, xb), (ya, yb)) = (self.ends(x), self.ends(y));
            self.nodes(xa, ya).then_with(|| self.nodes(xb, yb))
        })
    }
}

/// Hashes node handles in the sets of one update: a multiply-fold hash keyed by a random seed,
/// several times cheaper per handle than the standard library's SipHash.
#[derive(Clone, Copy)]
struct HandleHash(u64);

impl Default for HandleHash {
    fn default() -> Self {
        HandleHash(RandomState::new().hash_one(0x5EED_u64))
    }
}

struct HandleHasher {
    seed: u64,
    hash: u64,
}

impl Hasher for HandleHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u32(u32::from(b));
        }
    }

    fn write_u32(&mut self, x: u32) {
        let h = (self.hash ^ u64::from(x) ^ self.seed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.hash = h ^ (h >> 32);
    }

    fn finish(&self) -> u64 {
        self.hash
    }
}

impl BuildHasher for HandleHash {
    type Hasher = HandleHasher;

    fn build_hasher(&self) -> HandleHasher {
        HandleHasher {
            seed: self.0,
            hash: 0,
        }
    }
}

type HandleSet = HashSet<Handle, HandleHash>;
type HandleMap<V> = HashMap<Handle, V, HandleHash>;

#[inline]
fn key(a: Handle, b: Handle) -> (Handle, Handle) {
    if a <= b { (a, b) } else { (b, a) }
}

/// The update ran out of budget; the caller rebuilds.
#[derive(Debug)]
struct OverBudget;

type Step<T> = std::result::Result<T, OverBudget>;

/// Which edges of the previous version's adjacency belong to the graph the cut rule works on,
/// and with which weight.
#[derive(Default)]
struct Filter {
    /// The weight of every changed edge in that graph: its net new weight, or `None` for an
    /// edge that is not part of it (a removed edge, or a non-forest edge that got cheaper, which
    /// is offered to the forest after the cuts).
    weights: HashMap<(Handle, Handle), Option<u64>, HandleHash>,
}

impl Filter {
    /// Weight of the edge `{y, z}` (previous weight `w`) in the cut phase's graph, `None` if
    /// the edge is not part of it.
    fn weight(&self, y: Handle, z: Handle, w: u64) -> Option<u64> {
        match self.weights.get(&key(y, z)) {
            Some(&now) => now,
            None => Some(w),
        }
    }
}

/// One climb from a node towards its root: the nodes passed (`nodes[0]` is the start), the
/// weights of the edges between consecutive nodes and the position of every node.
struct Climb {
    nodes: Vec<Handle>,
    weights: Vec<u64>,
    seen: HandleMap<usize>,
    done: bool,
}

impl Climb {
    fn new(start: Handle, hash: HandleHash) -> Self {
        let mut seen = HandleMap::with_capacity_and_hasher(16, hash);
        seen.insert(start, 0);
        Climb {
            nodes: vec![start],
            weights: Vec::new(),
            seen,
            done: false,
        }
    }
}

/// Where two climbs ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Meet {
    /// At two different roots: the endpoints are in different trees.
    Apart,
    /// At their lowest common ancestor, at these positions of the two climbs.
    Joined(usize, usize),
}

/// One side of a cut, read breadth-first along forest edges.
struct Side {
    /// The nodes found so far, in the order they were found.
    order: Vec<Handle>,
    /// Position in `order` of the node being read, and of its next adjacency entry.
    next: usize,
    pos: usize,
    /// Parent of the node being read.
    up: Handle,
    seen: HandleSet,
    /// Edges from a node of this side (`a`) to a node not seen when the entry was read (`b`).
    candidates: Vec<Edge>,
}

impl Side {
    fn new(start: Handle, hash: HandleHash) -> Self {
        let mut seen = HandleSet::with_capacity_and_hasher(16, hash);
        seen.insert(start);
        Side {
            order: vec![start],
            next: 0,
            pos: 0,
            up: NO_HANDLE,
            seen,
            candidates: Vec::new(),
        }
    }

    /// Reads one adjacency entry; `false` once every node of the side has been read.
    fn advance(&mut self, cx: &mut Cx, old: &GraphState, filter: &Filter) -> Step<bool> {
        loop {
            let Some(&y) = self.order.get(self.next) else {
                return Ok(false);
            };
            let adj = old.out(y);
            if self.pos == 0 {
                self.up = cx.link(y).parent;
            }
            let Some(entry) = adj.get(self.pos) else {
                self.next += 1;
                self.pos = 0;
                continue;
            };
            cx.charge(1, 0)?;
            self.pos += 1;
            let z = entry.node;
            if z == y {
                return Ok(true);
            }
            if z == self.up || cx.link(z).parent == y {
                if self.seen.insert(z) {
                    self.order.push(z);
                }
            } else if !self.seen.contains(&z)
                && let Some(w) = filter.weight(y, z, entry.weight())
            {
                self.candidates.push(Edge { w, a: y, b: z });
            }
            return Ok(true);
        }
    }
}

/// The in-progress state of one update.
struct Cx {
    links: PVec<Link>,
    copies: CopyStats,
    order: EdgeOrder,
    hash: HandleHash,
    edges: usize,
    total: u128,
    stats: SpanningForestStats,
    budget: u64,
    ticker: Ticker,
}

impl Cx {
    fn link(&self, h: Handle) -> Link {
        *self.links.get(h as usize).expect("node in the forest")
    }

    fn set(&mut self, h: Handle, link: Link) {
        self.links.set(h as usize, link, &mut self.copies);
    }

    /// Whether `{u, v}` is an edge of the forest.
    fn joins(&self, u: Handle, v: Handle) -> bool {
        let parent = |h: Handle| self.links.get(h as usize).map(|l| l.parent);
        u != v && (parent(u) == Some(v) || parent(v) == Some(u))
    }

    /// Counts `scanned` adjacency entries and `steps` link reads or writes, unless that would
    /// exceed the budget.
    fn charge(&mut self, scanned: u64, steps: u64) -> Step<()> {
        self.ticker.tick();
        let s = &mut self.stats;
        if s.scanned_edges + s.tree_steps + scanned + steps > self.budget {
            return Err(OverBudget);
        }
        s.scanned_edges += scanned;
        s.tree_steps += steps;
        Ok(())
    }

    /// Climbs from `u` and `v` (distinct) alternately until the climbs meet or both reach a
    /// root. The first node one climb reaches that the other has passed is the lowest common
    /// ancestor: nodes above it are reached only after it.
    fn climb(&mut self, u: Handle, v: Handle) -> Step<([Climb; 2], Meet)> {
        let mut c = [Climb::new(u, self.hash), Climb::new(v, self.hash)];
        loop {
            let mut moved = false;
            for s in 0..2 {
                if c[s].done {
                    continue;
                }
                self.charge(0, 1)?;
                let x = *c[s].nodes.last().expect("a climb starts at a node");
                let l = self.link(x);
                if l.parent == x {
                    c[s].done = true;
                    continue;
                }
                moved = true;
                let i = c[s].nodes.len();
                c[s].nodes.push(l.parent);
                c[s].weights.push(l.weight());
                c[s].seen.insert(l.parent, i);
                if let Some(&j) = c[1 - s].seen.get(&l.parent) {
                    let meet = if s == 0 {
                        Meet::Joined(i, j)
                    } else {
                        Meet::Joined(j, i)
                    };
                    return Ok((c, meet));
                }
            }
            if !moved {
                return Ok((c, Meet::Apart));
            }
        }
    }

    /// The heaviest edge on the tree path of two climbs that met at positions `ends`, with the
    /// climb and position of its lower endpoint.
    fn heaviest(&self, c: &[Climb; 2], ends: [usize; 2]) -> Option<(Edge, usize, usize)> {
        let mut max: Option<(Edge, usize, usize)> = None;
        let mut max_key = None;
        for s in 0..2 {
            for k in 0..ends[s] {
                let f = Edge {
                    w: c[s].weights[k],
                    a: c[s].nodes[k],
                    b: c[s].nodes[k + 1],
                };
                let key = self.order.ranked(f);
                let heavier = match (max, key.zip(max_key)) {
                    (None, _) => true,
                    (Some(_), Some((fk, mk))) => fk > mk,
                    (Some((m, _, _)), None) => self.order.cmp(f, m) == Ordering::Greater,
                };
                if heavier {
                    max = Some((f, s, k));
                    max_key = key;
                }
            }
        }
        max
    }

    /// Re-roots a tree along `path` (a node, then each node's parent; `weights[i]` is the
    /// weight of the edge `path[i]`–`path[i + 1]`): every `path[i + 1]` becomes a child of
    /// `path[i]`. The caller then sets the link of `path[0]`.
    fn reverse(&mut self, path: &[Handle], weights: &[u64]) -> Step<()> {
        for (i, &w) in weights.iter().enumerate() {
            self.charge(0, 1)?;
            self.set(path[i + 1], Link::to(path[i], w));
        }
        Ok(())
    }

    /// The path from `a` to its root, as for [`Cx::reverse`].
    fn climb_to_root(&mut self, a: Handle) -> Step<(Vec<Handle>, Vec<u64>)> {
        let (mut nodes, mut weights) = (vec![a], Vec::new());
        loop {
            self.charge(0, 1)?;
            let x = *nodes.last().expect("starts at a");
            let l = self.link(x);
            if l.parent == x {
                return Ok((nodes, weights));
            }
            nodes.push(l.parent);
            weights.push(l.weight());
        }
    }

    /// Cycle rule: the forest of the graph plus `e` (whose endpoints differ).
    fn offer(&mut self, e: Edge) -> Step<()> {
        self.stats.inserted_edges += 1;
        let (c, meet) = self.climb(e.a, e.b)?;
        match meet {
            Meet::Apart => {
                // Join the trees, re-rooting the shallower endpoint's.
                let s = usize::from(c[1].nodes.len() < c[0].nodes.len());
                self.reverse(&c[s].nodes, &c[s].weights)?;
                self.set(c[s].nodes[0], Link::to(c[1 - s].nodes[0], e.w));
                self.edges += 1;
                self.total += u128::from(e.w);
            }
            Meet::Joined(iu, iv) => {
                let (f, s, k) = self
                    .heaviest(&c, [iu, iv])
                    .expect("distinct endpoints are joined by a path");
                if self.order.cmp(e, f) == Ordering::Less {
                    // The subtree below `f` holds the start of climb `s`: re-root it there.
                    self.reverse(&c[s].nodes[..=k], &c[s].weights[..k])?;
                    self.set(c[s].nodes[0], Link::to(c[1 - s].nodes[0], e.w));
                    self.total = self.total - u128::from(f.w) + u128::from(e.w);
                    self.stats.swapped_edges += 1;
                }
            }
        }
        Ok(())
    }

    /// Cut rule: removes the forest edge `{u, v}` and reconnects its two trees with the
    /// lightest edge between them in the cut phase's graph (`old` adjacency through `filter`).
    fn cut(&mut self, u: Handle, v: Handle, old: &GraphState, filter: &Filter) -> Step<()> {
        let (child, parent) = if self.link(u).parent == v {
            (u, v)
        } else {
            (v, u)
        };
        debug_assert_eq!(self.link(child).parent, parent, "cut a forest edge");
        self.stats.removed_edges += 1;
        self.total -= u128::from(self.link(child).weight());
        self.edges -= 1;
        self.set(child, Link::root(child));
        let mut sides = [Side::new(child, self.hash), Side::new(parent, self.hash)];
        let done = loop {
            if !sides[0].advance(self, old, filter)? {
                break 0;
            }
            if !sides[1].advance(self, old, filter)? {
                break 1;
            }
        };
        let side = &sides[done];
        let best = side
            .candidates
            .iter()
            .filter(|e| !side.seen.contains(&e.b))
            .min_by(|x, y| self.order.cmp(**x, **y))
            .copied();
        if let Some(e) = best {
            let (nodes, weights) = self.climb_to_root(e.a)?;
            self.reverse(&nodes, &weights)?;
            self.set(e.a, Link::to(e.b, e.w));
            self.edges += 1;
            self.total += u128::from(e.w);
            self.stats.reconnected_edges += 1;
        }
        Ok(())
    }

    /// Gives the forest edge `{u, v}` the lower weight `w`: a forest edge that gets cheaper
    /// stays the lightest edge across its cut.
    fn reweight(&mut self, u: Handle, v: Handle, w: u64) {
        let child = if self.link(u).parent == v { u } else { v };
        let link = self.link(child);
        self.total = self.total - u128::from(link.weight()) + u128::from(w);
        self.set(child, Link::to(link.parent, w));
    }
}

/// What one update does, in order.
#[derive(Default)]
struct Plan {
    /// Forest edges that got cheaper (weights updated in place).
    lowered: Vec<(Handle, Handle, u64)>,
    /// Forest edges to cut (dynamic policy), sorted by ID pair.
    cuts: Vec<(Handle, Handle)>,
    removed_nodes: Vec<Handle>,
    added_nodes: Vec<Handle>,
    /// Edges for the cycle rule, sorted by the edge order.
    offers: Vec<Edge>,
    filter: Filter,
}

impl SpanningForest {
    /// Builds the index (mode `Build`) with the conservative policy. `RequiresUndirected` for
    /// directed graphs.
    pub fn build(snapshot: &Snapshot) -> Result<Self> {
        Self::build_with(snapshot, UpdatePolicy::default())
    }

    /// Builds the index (mode `Build`) with an explicit update policy.
    pub fn build_with(snapshot: &Snapshot, policy: UpdatePolicy) -> Result<Self> {
        if snapshot.is_directed() {
            return Err(Error::RequiresUndirected);
        }
        Ok(Self::full(
            snapshot,
            policy,
            SpanningForestStats::new(UpdateMode::Build),
        ))
    }

    /// Kruskal's algorithm as in [`crate::minimum_spanning_forest`], then every tree rooted at
    /// the middle of a longest path (three breadth-first searches over the forest).
    fn full(snapshot: &Snapshot, policy: UpdatePolicy, mut stats: SpanningForestStats) -> Self {
        let state = snapshot.state();
        let n = state.bound;
        let ranks = snapshot.node_ranks();
        let mut sorted: Vec<(u64, u32, u32, Handle, Handle)> = Vec::with_capacity(state.edge_count);
        let ticker = Ticker::new();
        for (h, _) in state.nodes.iter() {
            ticker.tick();
            let u = h as Handle;
            let adj = state.out(u);
            stats.scanned_edges += adj.len() as u64;
            for a in adj {
                let (ru, rv) = (ranks[u as usize], ranks[a.node as usize]);
                if ru < rv {
                    sorted.push((a.weight(), ru, rv, u, a.node));
                }
            }
        }
        cancel::sort(&mut sorted);
        let mut dsu: Vec<Handle> = (0..n as Handle).collect();
        fn root(dsu: &mut [Handle], mut x: Handle) -> Handle {
            while dsu[x as usize] != x {
                let up = dsu[dsu[x as usize] as usize];
                dsu[x as usize] = up;
                x = up;
            }
            x
        }
        let mut forest: Vec<(Handle, Handle, u64)> = Vec::new();
        let mut total = 0u128;
        for (w, _, _, u, v) in sorted {
            ticker.tick();
            let (ru, rv) = (root(&mut dsu, u), root(&mut dsu, v));
            if ru != rv {
                dsu[ru as usize] = rv;
                forest.push((u, v, w));
                total += u128::from(w);
            }
        }
        drop(dsu);
        // Forest adjacency (compressed), each list in the edge order.
        let mut start = vec![0usize; n + 1];
        for &(u, v, _) in &forest {
            start[u as usize + 1] += 1;
            start[v as usize + 1] += 1;
        }
        for i in 0..n {
            start[i + 1] += start[i];
        }
        let mut fill = start.clone();
        let mut adj = vec![(NO_HANDLE, 0u64); 2 * forest.len()];
        for &(u, v, w) in &forest {
            adj[fill[u as usize]] = (v, w);
            fill[u as usize] += 1;
            adj[fill[v as usize]] = (u, w);
            fill[v as usize] += 1;
        }
        let tree = |x: Handle| &adj[start[x as usize]..start[x as usize + 1]];
        // Breadth-first order from `s` within its tree, with each node's predecessor.
        let mut mark = vec![false; n];
        let mut via = vec![NO_HANDLE; n];
        let mut bfs = |s: Handle, order: &mut Vec<Handle>, via: &mut [Handle]| {
            order.clear();
            order.push(s);
            mark[s as usize] = true;
            let mut i = 0;
            while let Some(&x) = order.get(i) {
                ticker.tick();
                i += 1;
                for &(y, _) in tree(x) {
                    if !mark[y as usize] {
                        mark[y as usize] = true;
                        via[y as usize] = x;
                        order.push(y);
                    }
                }
            }
            for &x in order.iter() {
                mark[x as usize] = false;
            }
        };
        // Trees are visited from their smallest ID, so the rooting does not depend on handles.
        let mut by_rank = vec![NO_HANDLE; ranks.len()];
        for h in 0..n {
            if state.contains(h as Handle) {
                by_rank[ranks[h] as usize] = h as Handle;
            }
        }
        let mut links = vec![Link::vacant(); n];
        let mut order = Vec::new();
        for &s in by_rank.iter().filter(|&&h| h != NO_HANDLE) {
            if !links[s as usize].is_vacant() {
                continue;
            }
            bfs(s, &mut order, &mut via);
            let far = *order.last().expect("the start is in its tree");
            bfs(far, &mut order, &mut via);
            // The breadth-first search from one end of a longest path ends at the other.
            let mut end = *order.last().expect("the start is in its tree");
            let mut length = 0usize;
            let mut x = end;
            while x != far {
                x = via[x as usize];
                length += 1;
            }
            for _ in 0..length / 2 {
                end = via[end as usize];
            }
            bfs(end, &mut order, &mut via);
            links[end as usize] = Link::root(end);
            for &x in &order[1..] {
                let p = via[x as usize];
                let w = tree(x)
                    .iter()
                    .find(|&&(y, _)| y == p)
                    .expect("forest edge to the predecessor")
                    .1;
                links[x as usize] = Link::to(p, w);
            }
        }
        SpanningForest {
            inner: Arc::new(ForestInner {
                snapshot: snapshot.clone(),
                policy,
                links: PVec::from_dense(&links),
                edges: forest.len(),
                total,
                stats,
            }),
        }
    }

    fn rebuild(&self, target: &Snapshot, mut stats: SpanningForestStats, reason: String) -> Self {
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        stats.copied_blocks = 0;
        Self::full(target, self.inner.policy, stats)
    }

    /// Update policy (see [`UpdatePolicy`] and the module documentation).
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.policy
    }

    /// The same index with another update policy for future [`SpanningForest::at`] calls.
    /// `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        let inner = &self.inner;
        SpanningForest {
            inner: Arc::new(ForestInner {
                snapshot: inner.snapshot.clone(),
                policy,
                links: inner.links.clone(),
                edges: inner.edges,
                total: inner.total,
                stats: inner.stats.clone(),
            }),
        }
    }

    /// Index for `target` (same version or a strict descendant). Same error contract as
    /// [`crate::ShortestPaths::at`]; removals and weight increases are handled as described by
    /// the index's [`UpdatePolicy`].
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        let me = &self.inner.snapshot;
        if !me.same_lineage(target) {
            return Err(Error::UnrelatedLineage);
        }
        if me.same_version(target) {
            return Ok(self.clone());
        }
        let path =
            descendant_path(me.meta(), target.meta()).ok_or_else(|| Error::NotDescendant {
                from: me.version_id().to_string(),
                to: target.version_id().to_string(),
            })?;
        let mut stats = SpanningForestStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        let state = target.state();
        let mut cx = Cx {
            links: self.inner.links.clone(),
            copies: CopyStats::default(),
            order: EdgeOrder::new(target),
            hash: HandleHash::default(),
            edges: self.inner.edges,
            total: self.inner.total,
            stats,
            budget: ((state.bound + 2 * state.edge_count) as u64).max(4096),
            ticker: Ticker::new(),
        };
        let mut plan = Plan::default();
        match self.inner.policy {
            UpdatePolicy::Conservative => {
                let changes = classify(&path, target, true);
                cx.stats.changed_edges = changes.changed_edges;
                if let Some(reason) = changes.reason {
                    return Ok(self.rebuild(target, cx.stats, reason));
                }
                plan.added_nodes = changes.added_nodes;
                for (&(u, v), &w) in &changes.arcs {
                    if cx.joins(u, v) {
                        plan.lowered.push((u, v, w));
                    } else if u != v {
                        plan.offers.push(Edge { w, a: u, b: v });
                    }
                }
            }
            UpdatePolicy::Dynamic => {
                let (nodes, edges) = compose(&path);
                cx.stats.changed_edges = edges.len() as u64;
                for (h, change) in nodes {
                    match change {
                        (true, false) => plan.removed_nodes.push(h),
                        (false, true) => plan.added_nodes.push(h),
                        _ => {}
                    }
                }
                plan.filter.weights.reserve(edges.len());
                for (&(u, v), &(before, after)) in &edges {
                    plan.filter.weights.insert((u, v), after);
                    if u == v {
                        continue;
                    }
                    let forest = before.is_some() && cx.joins(u, v);
                    match (before, after) {
                        (None, Some(a)) => plan.offers.push(Edge { w: a, a: u, b: v }),
                        (Some(_), None) if forest => plan.cuts.push((u, v)),
                        (Some(b), Some(a)) if a < b && forest => plan.lowered.push((u, v, a)),
                        (Some(b), Some(a)) if a < b => {
                            plan.offers.push(Edge { w: a, a: u, b: v });
                            plan.filter.weights.insert((u, v), None);
                        }
                        (Some(b), Some(a)) if a > b && forest => plan.cuts.push((u, v)),
                        _ => {}
                    }
                }
                let order = &cx.order;
                plan.cuts.sort_unstable_by(|&(a, b), &(c, d)| {
                    let (x, y) = (
                        order.ends(Edge { w: 0, a, b }),
                        order.ends(Edge { w: 0, a: c, b: d }),
                    );
                    order.nodes(x.0, y.0).then_with(|| order.nodes(x.1, y.1))
                });
            }
        }
        let order = &cx.order;
        plan.offers.sort_unstable_by(|x, y| order.cmp(*x, *y));
        plan.lowered.sort_unstable();
        plan.removed_nodes.sort_unstable();
        plan.added_nodes.sort_unstable();
        match cx.run(&plan, me.state()) {
            Ok(()) => {
                let mut stats = cx.stats;
                stats.copied_blocks = cx.copies.copied + cx.copies.created;
                Ok(SpanningForest {
                    inner: Arc::new(ForestInner {
                        snapshot: target.clone(),
                        policy: self.inner.policy,
                        links: cx.links,
                        edges: cx.edges,
                        total: cx.total,
                        stats,
                    }),
                })
            }
            Err(OverBudget) => {
                let reason = "spanning forest maintenance work exceeded the size of the graph";
                Ok(self.rebuild(target, cx.stats, reason.to_string()))
            }
        }
    }

    /// Number of edges in the forest: the number of nodes minus the number of trees (connected
    /// components, isolated nodes included).
    pub fn edge_count(&self) -> usize {
        self.inner.edges
    }

    /// Sum of the forest's edge weights (exact).
    pub fn total_weight(&self) -> u128 {
        self.inner.total
    }

    /// The forest's edges `(u, v, weight)` with `u <= v`, sorted by `(u, v)`: exactly
    /// [`crate::minimum_spanning_forest`] of this version. `O(n log n)`.
    pub fn edges(&self) -> Vec<WeightedEdge> {
        let names = self.inner.snapshot.names();
        let mut out = Vec::with_capacity(self.inner.edges);
        self.inner.links.for_each(|h, l| {
            let h = h as Handle;
            if l.parent != h {
                let (a, b) = (names.arc(h), names.arc(l.parent));
                out.push(if a <= b {
                    (a, b, l.weight())
                } else {
                    (b, a, l.weight())
                });
            }
        });
        out.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        out
    }

    /// Whether the edge between `u` and `v` belongs to the forest (never for `u == v`).
    /// `NodeNotFound` if either node is not in this version. `O(log n)`.
    pub fn in_forest(&self, u: &str, v: &str) -> Result<bool> {
        let snap = &self.inner.snapshot;
        let (hu, hv) = (snap.resolve(u)?, snap.resolve(v)?);
        let parent = |h: Handle| self.inner.links.get(h as usize).map(|l| l.parent);
        Ok(hu != hv && (parent(hu) == Some(hv) || parent(hv) == Some(hu)))
    }

    /// The edges whose place in the forest differs from `self` to `other`: `(u, v, old, new)`
    /// with `u <= v` and the weights in the two forests (`None`: not in the forest), sorted by
    /// `(u, v)`. Edges of nodes that only one version has are included. The indexes may describe
    /// any two versions of one lineage (siblings included); `UnrelatedLineage` otherwise. Cost:
    /// the regions of the trie of parent links that the indexes do not share (all of it when one
    /// was rebuilt).
    ///
    /// ```
    /// use chronograph_core::{Graph, SpanningForest};
    /// use std::sync::Arc;
    ///
    /// let mut g = Graph::undirected();
    /// g.add_nodes(["a", "b", "c"])?;
    /// g.add_edges([("a", "b", 4), ("b", "c", 5)])?;
    /// let before = SpanningForest::build(&g.commit("path"))?;
    /// g.add_edge("a", "c", 1)?;
    /// let after = before.at(&g.commit("triangle"))?;
    /// let [a, b, c]: [Arc<str>; 3] = ["a", "b", "c"].map(Arc::from);
    /// let swap = [(a, c.clone(), None, Some(1)), (b, c, Some(5), None)];
    /// assert_eq!(before.diff(&after)?, swap);
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn diff(&self, other: &SpanningForest) -> Result<Vec<ForestChange>> {
        let (a, b) = (&self.inner, &other.inner);
        if !a.snapshot.same_lineage(&b.snapshot) {
            return Err(Error::UnrelatedLineage);
        }
        // A re-rooted path holds its edges at their other ends, so the two weights of an edge may
        // come from different slots.
        let mut edges: HashMap<(Handle, Handle), (Option<u64>, Option<u64>)> = HashMap::new();
        a.links.diff_with(&b.links, |i, old, new| {
            if old == new {
                return;
            }
            let h = i as Handle;
            let edge = |l: Option<&Link>| {
                l.filter(|l| l.parent != h)
                    .map(|l| (key(h, l.parent), l.weight()))
            };
            if let Some((e, w)) = edge(old) {
                edges.entry(e).or_default().0 = Some(w);
            }
            if let Some((e, w)) = edge(new) {
                edges.entry(e).or_default().1 = Some(w);
            }
        });
        let names = a.snapshot.names();
        let mut out: Vec<ForestChange> = edges
            .into_iter()
            .filter(|(_, (old, new))| old != new)
            .map(|((x, y), (old, new))| {
                let (x, y) = (names.arc(x), names.arc(y));
                if x <= y {
                    (x, y, old, new)
                } else {
                    (y, x, old, new)
                }
            })
            .collect();
        out.sort_unstable();
        Ok(out)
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
    pub fn stats(&self) -> &SpanningForestStats {
        &self.inner.stats
    }
}

impl Cx {
    /// Applies a plan: cheaper forest edges, cuts against the previous version's adjacency
    /// `old`, node removals and additions, then the cycle rule.
    fn run(&mut self, plan: &Plan, old: &GraphState) -> Step<()> {
        for &(u, v, w) in &plan.lowered {
            self.reweight(u, v, w);
        }
        for &(u, v) in &plan.cuts {
            self.cut(u, v, old, &plan.filter)?;
        }
        for &h in &plan.removed_nodes {
            // Every edge of a removed node was cut, and none of them can reconnect a cut.
            debug_assert_eq!(self.link(h), Link::root(h));
            self.set(h, Link::vacant());
        }
        for &h in &plan.added_nodes {
            self.set(h, Link::root(h));
        }
        for &e in &plan.offers {
            self.offer(e)?;
        }
        Ok(())
    }
}

/// Builds a [`SpanningForest`] index with the conservative policy (same as
/// [`SpanningForest::build`]).
pub fn spanning_forest(snapshot: &Snapshot) -> Result<SpanningForest> {
    SpanningForest::build(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Graph, minimum_spanning_forest};

    fn graph(nodes: &[&str], edges: &[(&str, &str, u64)]) -> Graph {
        let mut g = Graph::undirected();
        g.add_nodes(nodes.iter().copied()).unwrap();
        g.add_edges(edges.iter().copied()).unwrap();
        g
    }

    /// The update state of `index` moving to `target` (an unlimited budget unless given).
    fn context(index: &SpanningForest, target: &Snapshot, budget: u64) -> Cx {
        Cx {
            links: index.inner.links.clone(),
            copies: CopyStats::default(),
            order: EdgeOrder::new(target),
            hash: HandleHash::default(),
            edges: index.inner.edges,
            total: index.inner.total,
            stats: SpanningForestStats::new(UpdateMode::Incremental),
            budget,
            ticker: Ticker::new(),
        }
    }

    fn h(s: &Snapshot, id: &str) -> Handle {
        s.resolve(id).unwrap()
    }

    /// The forest of an update state in the format of `minimum_spanning_forest`.
    fn forest_of(cx: &Cx, s: &Snapshot) -> Vec<WeightedEdge> {
        let names = s.names();
        let mut out = Vec::new();
        cx.links.for_each(|x, l| {
            if l.parent != x as Handle {
                let (a, b) = (names.arc(x as Handle), names.arc(l.parent));
                out.push(if a <= b {
                    (a, b, l.weight())
                } else {
                    (b, a, l.weight())
                });
            }
        });
        out.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        out
    }

    /// Checks that the links form a rooted forest of `s` whose edges exist with the stored
    /// weights, that the counters agree with it, and that it is the minimum spanning forest.
    fn check_invariants(index: &SpanningForest, ctx: &str) {
        let s = index.snapshot();
        let state = s.state();
        let names = s.names();
        let links = &index.inner.links;
        let (mut edges, mut total) = (0usize, 0u128);
        links.for_each(|x, _| assert!(state.contains(x as Handle), "{ctx}: stale link {x}"));
        for (x, _) in state.nodes.iter() {
            let x = x as Handle;
            let l = *links
                .get(x as usize)
                .unwrap_or_else(|| panic!("{ctx}: no link"));
            if l.parent != x {
                assert_eq!(
                    state.edge_weight(x, l.parent, &names),
                    Some(l.weight()),
                    "{ctx}: forest edge {x}-{} is not an edge of the version",
                    l.parent
                );
                edges += 1;
                total += u128::from(l.weight());
            }
            let mut y = x;
            for _ in 0..=state.node_count() {
                let p = links.get(y as usize).unwrap().parent;
                if p == y {
                    break;
                }
                y = p;
            }
            assert_eq!(links.get(y as usize).unwrap().parent, y, "{ctx}: cycle");
        }
        assert_eq!(
            (index.edge_count(), index.total_weight()),
            (edges, total),
            "{ctx}"
        );
        assert_eq!(index.edges(), minimum_spanning_forest(s).unwrap(), "{ctx}");
    }

    #[test]
    fn climbs_find_the_heaviest_path_edge_in_edge_order() {
        // A path a-b-c-d-e-f plus an isolated node: b-c and c-d tie on weight, and c-d comes
        // later in the edge order (its smaller endpoint "c" follows "b").
        let mut g = graph(
            &["a", "b", "c", "d", "e", "f", "g"],
            &[
                ("a", "b", 2),
                ("b", "c", 5),
                ("c", "d", 5),
                ("d", "e", 1),
                ("e", "f", 3),
            ],
        );
        let s = g.commit("");
        let index = SpanningForest::build(&s).unwrap();
        let mut cx = context(&index, &s, u64::MAX);
        let (a, b, c, d, e, f, iso) = (
            h(&s, "a"),
            h(&s, "b"),
            h(&s, "c"),
            h(&s, "d"),
            h(&s, "e"),
            h(&s, "f"),
            h(&s, "g"),
        );
        // The build roots the path at its middle (c or d): no node is deeper than 3.
        for x in [a, b, c, d, e, f] {
            assert!(cx.climb_to_root(x).unwrap().0.len() <= 4);
        }
        for (u, v, heaviest) in [
            (a, f, (5, c, d)),
            (f, a, (5, c, d)),
            (a, c, (5, b, c)),
            (d, f, (3, e, f)),
            (e, d, (1, d, e)),
        ] {
            let steps = cx.stats.tree_steps;
            let (climbs, meet) = cx.climb(u, v).unwrap();
            let Meet::Joined(iu, iv) = meet else {
                panic!("{u} and {v} share a tree")
            };
            assert_eq!(
                climbs[0].nodes[iu], climbs[1].nodes[iv],
                "lowest common ancestor"
            );
            let (top, _, _) = cx.heaviest(&climbs, [iu, iv]).unwrap();
            let got = cx.order.ends(top);
            assert_eq!((top.w, got.0, got.1), heaviest, "{u}-{v}");
            // Alternating climbs read at most twice the longer half of the path (plus roots).
            let length = (iu + iv) as u64;
            assert!(cx.stats.tree_steps - steps <= 2 * length + 2);
        }
        let (climbs, meet) = cx.climb(a, iso).unwrap();
        assert_eq!(meet, Meet::Apart);
        assert_eq!(climbs[1].nodes, vec![iso]);
        // A budget that the climbs cannot cover stops them.
        let mut tight = context(&index, &s, 2);
        assert!(tight.climb(a, f).is_err());
        assert_eq!(tight.stats.tree_steps, 2);
    }

    #[test]
    fn offers_swap_the_heaviest_path_edge_or_join_trees() {
        let mut g = graph(
            &["a", "b", "c", "d", "x", "y"],
            &[("a", "b", 4), ("a", "c", 4), ("a", "d", 4), ("x", "y", 1)],
        );
        let base = g.commit("");
        let index = SpanningForest::build(&base).unwrap();
        g.add_edges([("c", "d", 4), ("b", "d", 3), ("d", "x", 9)])
            .unwrap();
        let s = g.commit("");
        let mut cx = context(&index, &s, u64::MAX);
        let e = |u: &str, v: &str, w: u64| Edge {
            w,
            a: h(&s, u),
            b: h(&s, v),
        };
        // Ties on weight: c-d comes after a-c and a-d (its smaller endpoint "c" follows "a"),
        // so the heaviest edge a-d on the path c-a-d stays.
        cx.offer(e("c", "d", 4)).unwrap();
        assert_eq!(cx.stats.swapped_edges, 0);
        // b-d (3) is lighter than a-d (4), the heaviest edge on b-a-d.
        cx.offer(e("b", "d", 3)).unwrap();
        assert_eq!(cx.stats.swapped_edges, 1);
        assert!(!cx.joins(h(&s, "a"), h(&s, "d")));
        // d-x joins the two trees.
        cx.offer(e("d", "x", 9)).unwrap();
        assert_eq!((cx.edges, cx.total), (5, 4 + 4 + 3 + 1 + 9));
        assert_eq!(forest_of(&cx, &s), minimum_spanning_forest(&s).unwrap());
        assert_eq!(cx.stats.inserted_edges, 3);
    }

    #[test]
    fn cuts_reconnect_with_the_lightest_crossing_edge_from_the_smaller_side() {
        // A ten-node path (the large side) and two nodes x, y hanging from it by y-b0.
        let big: Vec<String> = (0..10).map(|i| format!("b{i}")).collect();
        let mut nodes: Vec<&str> = big.iter().map(String::as_str).collect();
        nodes.extend(["x", "y"]);
        let mut edges: Vec<(&str, &str, u64)> = big
            .windows(2)
            .map(|p| (p[0].as_str(), p[1].as_str(), 1))
            .collect();
        edges.extend([
            ("y", "b0", 1),
            ("x", "y", 1),
            ("x", "b5", 7),
            ("y", "b9", 7),
            ("x", "b3", 9),
        ]);
        let mut g = graph(&nodes, &edges);
        let before = g.commit("");
        let index = SpanningForest::build(&before).unwrap();
        g.remove_edge("y", "b0").unwrap();
        let after = g.commit("");
        let mut cx = context(&index, &after, u64::MAX);
        let (y, b0) = (h(&after, "y"), h(&after, "b0"));
        let mut filter = Filter::default();
        filter.weights.insert(key(y, b0), None);
        cx.cut(y, b0, before.state(), &filter).unwrap();
        // b5-x and b9-y tie on weight; "b5" < "b9" decides.
        assert!(cx.joins(h(&after, "x"), h(&after, "b5")));
        assert_eq!((cx.stats.removed_edges, cx.stats.reconnected_edges), (1, 1));
        assert_eq!(
            forest_of(&cx, &after),
            minimum_spanning_forest(&after).unwrap()
        );
        // {x, y} has 2 + 3 entries in the old adjacency (b0, x, b9 at y; y, b5, b3 at x): the
        // search stops after reading them, with at most as many entries read on the other side.
        assert!(cx.stats.scanned_edges <= 2 * 6 + 1, "{:?}", cx.stats);
        // Without a crossing edge the cut leaves two trees.
        let mut g = graph(&["p", "q", "r"], &[("p", "q", 2), ("q", "r", 2)]);
        let before = g.commit("");
        let index = SpanningForest::build(&before).unwrap();
        g.remove_edge("q", "r").unwrap();
        let after = g.commit("");
        let mut cx = context(&index, &after, u64::MAX);
        let (q, r) = (h(&after, "q"), h(&after, "r"));
        let mut filter = Filter::default();
        filter.weights.insert(key(q, r), None);
        cx.cut(q, r, before.state(), &filter).unwrap();
        assert_eq!((cx.edges, cx.total, cx.stats.reconnected_edges), (1, 2, 0));
    }

    #[test]
    fn a_heavier_forest_edge_competes_with_its_own_replacements() {
        let mut g = graph(
            &["a", "b", "c"],
            &[("a", "b", 1), ("b", "c", 2), ("a", "c", 5)],
        );
        let index = SpanningForest::build_with(&g.commit(""), UpdatePolicy::Dynamic).unwrap();
        // Still lighter than a-c: a-b stays (re-linked by its own cut).
        g.set_weight("a", "b", 4).unwrap();
        let v2 = index.at(&g.commit("")).unwrap();
        assert_eq!(v2.stats().reconnected_edges, 1);
        assert!(v2.in_forest("a", "b").unwrap());
        // Heavier than a-c: replaced.
        g.set_weight("a", "b", 6).unwrap();
        let v3 = v2.at(&g.commit("")).unwrap();
        assert!(!v3.in_forest("a", "b").unwrap() && v3.in_forest("a", "c").unwrap());
        assert_eq!((v3.total_weight(), v3.mode()), (7, UpdateMode::Incremental));
        for v in [&v2, &v3] {
            check_invariants(v, "reweighted");
        }
    }

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            (z ^ (z >> 31)) % n
        }
    }

    #[test]
    fn ranks_and_id_bytes_give_the_same_edge_order() {
        // Interning order differs from byte order; "A" < "Z" < "a" < "aa" < "ab" < "b" < "zz" <
        // "é" < "日本" in UTF-8 bytes.
        let ids = ["é", "Z", "a", "aa", "b", "ab", "A", "zz", "日本"];
        let mut rng = Rng(3);
        let mut g = Graph::undirected();
        g.add_nodes(ids).unwrap();
        for _ in 0..30 {
            let (u, v) = (ids[rng.below(9) as usize], ids[rng.below(9) as usize]);
            if u != v && !g.has_edge(u, v) {
                g.add_edge(u, v, rng.below(2)).unwrap();
            }
        }
        let s = g.commit("");
        SpanningForest::build(&s).unwrap(); // computes the lineage's rank table
        let ranked = EdgeOrder::new(&s);
        assert!(ranked.ranks.is_some());
        let bytes = EdgeOrder {
            names: s.names(),
            ranks: None,
        };
        let edges: Vec<(Edge, (u64, String, String))> = s
            .edges()
            .into_iter()
            .map(|(u, v, w)| {
                let e = Edge {
                    w,
                    a: h(&s, &v),
                    b: h(&s, &u),
                };
                (e, (w, u.to_string(), v.to_string()))
            })
            .collect();
        for (x, kx) in &edges {
            for (y, ky) in &edges {
                let expected = kx.cmp(ky);
                assert_eq!(ranked.cmp(*x, *y), expected, "{kx:?} {ky:?}");
                assert_eq!(bytes.cmp(*x, *y), expected, "{kx:?} {ky:?}");
            }
        }
    }

    #[test]
    fn forest_invariants_hold_along_random_histories() {
        let mut modes = [0u64; 3];
        for seed in 0..40u64 {
            let mut rng = Rng(seed);
            let mut g = Graph::undirected();
            let names: Vec<String> = (0..12).map(|i| format!("n{i:02}")).collect();
            g.add_nodes(names.iter().map(String::as_str)).unwrap();
            let base = g.commit("");
            let mut index = [
                SpanningForest::build(&base).unwrap(),
                SpanningForest::build_with(&base, UpdatePolicy::Dynamic).unwrap(),
            ];
            for step in 0..30 {
                for _ in 0..1 + rng.below(4) {
                    let u = &names[rng.below(12) as usize];
                    let v = &names[rng.below(12) as usize];
                    let w = rng.below(4);
                    let present = g.has_node(u) && g.has_node(v);
                    match rng.below(6) {
                        0 if g.has_node(u) && rng.below(4) == 0 => g.remove_node(u).unwrap(),
                        0 if !g.has_node(u) => g.add_node(u).unwrap(),
                        1 | 2 if present && g.has_edge(u, v) => g.remove_edge(u, v).unwrap(),
                        3 if present && g.has_edge(u, v) => g.set_weight(u, v, w).unwrap(),
                        _ if present && !g.has_edge(u, v) => g.add_edge(u, v, w).unwrap(),
                        _ => {}
                    }
                }
                let s = g.commit("");
                for (i, x) in index.iter_mut().enumerate() {
                    *x = x.at(&s).unwrap();
                    check_invariants(x, &format!("seed {seed} step {step} policy {i}"));
                    modes[match x.mode() {
                        UpdateMode::Build => 0,
                        UpdateMode::Incremental => 1,
                        UpdateMode::Rebuild => 2,
                    }] += 1;
                }
            }
        }
        assert!(modes[1] > 1000 && modes[2] > 100, "{modes:?}");
    }
}

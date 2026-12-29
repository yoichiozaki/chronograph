//! Planarity testing by the left-right criterion (de Fraysseix and Rosenstiehl; Brandes'
//! formulation), ported from NetworkX's non-recursive `LRPlanarity`: a planar embedding as
//! clockwise rotations, or a Kuratowski subgraph certifying non-planarity.
//!
//! Directed graphs are tested as undirected; self-loops and edge weights are ignored.

use std::collections::HashMap;

use super::components::bucket_sort;
use super::frozen::Frozen;
use super::{Edge, NodeMap, to_edge, to_map};
use crate::cancel::{Ticker, poll};
use crate::error::Result;
use crate::graph::Snapshot;

const NONE: usize = usize::MAX;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Interval {
    low: usize,
    high: usize,
}

impl Interval {
    const EMPTY: Interval = Interval {
        low: NONE,
        high: NONE,
    };

    fn empty(&self) -> bool {
        self.low == NONE && self.high == NONE
    }
}

#[derive(Clone, Copy, Debug)]
struct ConflictPair {
    left: Interval,
    right: Interval,
}

impl ConflictPair {
    fn swap(&mut self) {
        std::mem::swap(&mut self.left, &mut self.right);
    }
}

/// A rotation system: for every node, its neighbors in clockwise order as a circular list,
/// and the node's first ("leftmost") neighbor, maintained as NetworkX's `PlanarEmbedding`.
struct Rotation {
    cw: Vec<HashMap<usize, usize>>,
    ccw: Vec<HashMap<usize, usize>>,
    first: Vec<usize>,
}

impl Rotation {
    fn new(n: usize) -> Rotation {
        Rotation {
            cw: vec![HashMap::new(); n],
            ccw: vec![HashMap::new(); n],
            first: vec![NONE; n],
        }
    }

    /// Adds the half-edge `v -> w`: the first one of `v`, or clockwise right after `ccw_ref`,
    /// or counterclockwise right before `cw_ref`.
    fn add(&mut self, v: usize, w: usize, cw_ref: Option<usize>, ccw_ref: Option<usize>) {
        if self.cw[v].is_empty() {
            self.cw[v].insert(w, w);
            self.ccw[v].insert(w, w);
            self.first[v] = w;
            return;
        }
        if let Some(r) = cw_ref {
            let before = self.ccw[v][&r];
            self.cw[v].insert(w, r);
            self.ccw[v].insert(w, before);
            self.cw[v].insert(before, w);
            self.ccw[v].insert(r, w);
            if r == self.first[v] {
                self.first[v] = w;
            }
        } else if let Some(r) = ccw_ref {
            let after = self.cw[v][&r];
            self.cw[v].insert(w, after);
            self.ccw[v].insert(w, r);
            self.ccw[v].insert(after, w);
            self.cw[v].insert(r, w);
        }
    }

    fn add_first(&mut self, v: usize, w: usize) {
        let first = self.first[v];
        let reference = (first != NONE).then_some(first);
        self.add(v, w, reference, None);
    }

    fn order(&self, v: usize) -> Vec<usize> {
        let start = self.first[v];
        if start == NONE {
            return Vec::new();
        }
        let mut out = vec![start];
        let mut x = self.cw[v][&start];
        while x != start {
            out.push(x);
            x = self.cw[v][&x];
        }
        out
    }
}

/// The left-right planarity test on a simple undirected graph given by neighbor lists (in the
/// order the depth-first searches visit them). Returns the embedding, or `None` if the graph is
/// not planar.
struct Lr<'a> {
    adj: &'a [Vec<usize>],
    from: Vec<usize>,
    to: Vec<usize>,
    oriented: HashMap<(usize, usize), usize>,
    out: Vec<Vec<usize>>,
    ordered: Vec<Vec<usize>>,
    height: Vec<usize>,
    parent: Vec<usize>,
    lowpt: Vec<i64>,
    lowpt2: Vec<i64>,
    depth: Vec<i64>,
    reference: Vec<usize>,
    side: Vec<i64>,
    stack: Vec<ConflictPair>,
    bottom: Vec<usize>,
    lowpt_edge: Vec<usize>,
    ticker: Ticker,
    #[cfg(test)]
    depth_reads: usize,
}

impl<'a> Lr<'a> {
    fn new(adj: &'a [Vec<usize>]) -> Lr<'a> {
        let n = adj.len();
        Lr {
            adj,
            from: Vec::new(),
            to: Vec::new(),
            oriented: HashMap::new(),
            out: vec![Vec::new(); n],
            ordered: vec![Vec::new(); n],
            height: vec![NONE; n],
            parent: vec![NONE; n],
            lowpt: Vec::new(),
            lowpt2: Vec::new(),
            depth: Vec::new(),
            reference: Vec::new(),
            side: Vec::new(),
            stack: Vec::new(),
            bottom: Vec::new(),
            lowpt_edge: Vec::new(),
            ticker: Ticker::new(),
            #[cfg(test)]
            depth_reads: 0,
        }
    }

    /// Orients the component of `root`. `ind` and `resume` are per-node scratch, shared by the
    /// roots of one phase: each search leaves only its own component's entries changed.
    fn orient(&mut self, root: usize, ind: &mut [usize], resume: &mut [bool]) {
        let mut dfs = vec![root];
        while let Some(v) = dfs.pop() {
            let e = self.parent[v];
            while ind[v] < self.adj[v].len() {
                self.ticker.tick();
                let w = self.adj[v][ind[v]];
                let id;
                if resume[v] {
                    resume[v] = false;
                    id = self.oriented[&(v, w)];
                } else {
                    if self.oriented.contains_key(&(v, w)) || self.oriented.contains_key(&(w, v)) {
                        ind[v] += 1;
                        continue;
                    }
                    id = self.from.len();
                    self.oriented.insert((v, w), id);
                    self.from.push(v);
                    self.to.push(w);
                    self.out[v].push(id);
                    let h = self.height[v] as i64;
                    self.lowpt.push(h);
                    self.lowpt2.push(h);
                    self.depth.push(0);
                    if self.height[w] == NONE {
                        self.parent[w] = id;
                        self.height[w] = self.height[v] + 1;
                        dfs.push(v);
                        dfs.push(w);
                        resume[v] = true;
                        break;
                    }
                    self.lowpt[id] = self.height[w] as i64;
                }
                self.depth[id] =
                    2 * self.lowpt[id] + i64::from(self.lowpt2[id] < self.height[v] as i64);
                if e != NONE {
                    if self.lowpt[id] < self.lowpt[e] {
                        self.lowpt2[e] = self.lowpt[e].min(self.lowpt2[id]);
                        self.lowpt[e] = self.lowpt[id];
                    } else if self.lowpt[id] > self.lowpt[e] {
                        self.lowpt2[e] = self.lowpt2[e].min(self.lowpt[id]);
                    } else {
                        self.lowpt2[e] = self.lowpt2[e].min(self.lowpt2[id]);
                    }
                }
                ind[v] += 1;
            }
        }
    }

    fn conflicting(&self, i: Interval, b: usize) -> bool {
        !i.empty() && i.high != NONE && self.lowpt[i.high] > self.lowpt[b]
    }

    fn lowest(&self, p: &ConflictPair) -> i64 {
        let low = |i: &Interval| {
            if i.low == NONE {
                i64::MAX
            } else {
                self.lowpt[i.low]
            }
        };
        if p.left.empty() {
            low(&p.right)
        } else if p.right.empty() {
            low(&p.left)
        } else {
            low(&p.left).min(low(&p.right))
        }
    }

    fn set_ref(&mut self, e: usize, value: usize) {
        if e != NONE {
            self.reference[e] = value;
        }
    }

    fn add_constraints(&mut self, ei: usize, e: usize) -> bool {
        let mut p = ConflictPair {
            left: Interval::EMPTY,
            right: Interval::EMPTY,
        };
        while let Some(mut q) = self.stack.pop() {
            if !q.left.empty() {
                q.swap();
            }
            if !q.left.empty() {
                return false;
            }
            if q.right.low != NONE && self.lowpt[q.right.low] > self.lowpt[e] {
                if p.right.empty() {
                    p.right = q.right;
                } else {
                    self.set_ref(p.right.low, q.right.high);
                }
                p.right.low = q.right.low;
            } else {
                let target = self.lowpt_edge[e];
                self.set_ref(q.right.low, target);
            }
            if self.stack.len() == self.bottom[ei] {
                break;
            }
        }
        while let Some(&top) = self.stack.last() {
            if !(self.conflicting(top.left, ei) || self.conflicting(top.right, ei)) {
                break;
            }
            let mut q = self.stack.pop().expect("the stack has a top");
            if self.conflicting(q.right, ei) {
                q.swap();
            }
            if self.conflicting(q.right, ei) {
                return false;
            }
            self.set_ref(p.right.low, q.right.high);
            if q.right.low != NONE {
                p.right.low = q.right.low;
            }
            if p.left.empty() {
                p.left = q.left;
            } else {
                self.set_ref(p.left.low, q.left.high);
            }
            p.left.low = q.left.low;
        }
        if !(p.left.empty() && p.right.empty()) {
            self.stack.push(p);
        }
        true
    }

    fn remove_back_edges(&mut self, e: usize) {
        let u = self.from[e];
        while let Some(top) = self.stack.last() {
            if self.lowest(top) != self.height[u] as i64 {
                break;
            }
            let p = self.stack.pop().expect("the stack has a top");
            if p.left.low != NONE {
                self.side[p.left.low] = -1;
            }
        }
        if let Some(mut p) = self.stack.pop() {
            while p.left.high != NONE && self.to[p.left.high] == u {
                p.left.high = self.reference[p.left.high];
            }
            if p.left.high == NONE && p.left.low != NONE {
                self.reference[p.left.low] = p.right.low;
                self.side[p.left.low] = -1;
                p.left.low = NONE;
            }
            while p.right.high != NONE && self.to[p.right.high] == u {
                p.right.high = self.reference[p.right.high];
            }
            if p.right.high == NONE && p.right.low != NONE {
                self.reference[p.right.low] = p.left.low;
                self.side[p.right.low] = -1;
                p.right.low = NONE;
            }
            self.stack.push(p);
        }
        if self.lowpt[e] < self.height[u] as i64
            && let Some(top) = self.stack.last()
        {
            let (hl, hr) = (top.left.high, top.right.high);
            self.reference[e] = if hl != NONE && (hr == NONE || self.lowpt[hl] > self.lowpt[hr]) {
                hl
            } else {
                hr
            };
        }
    }

    /// Tests the component of `root`, with scratch as [`Lr::orient`].
    fn test(&mut self, root: usize, ind: &mut [usize], resume: &mut [bool]) -> bool {
        let mut dfs = vec![root];
        while let Some(v) = dfs.pop() {
            let e = self.parent[v];
            let mut skip_final = false;
            while ind[v] < self.ordered[v].len() {
                self.ticker.tick();
                let ei = self.ordered[v][ind[v]];
                let w = self.to[ei];
                if resume[v] {
                    resume[v] = false;
                } else {
                    self.bottom[ei] = self.stack.len();
                    if ei == self.parent[w] {
                        dfs.push(v);
                        dfs.push(w);
                        resume[v] = true;
                        skip_final = true;
                        break;
                    }
                    self.lowpt_edge[ei] = ei;
                    self.stack.push(ConflictPair {
                        left: Interval::EMPTY,
                        right: Interval { low: ei, high: ei },
                    });
                }
                if self.lowpt[ei] < self.height[v] as i64 {
                    if ind[v] == 0 {
                        self.lowpt_edge[e] = self.lowpt_edge[ei];
                    } else if !self.add_constraints(ei, e) {
                        return false;
                    }
                }
                ind[v] += 1;
            }
            if !skip_final && e != NONE {
                self.remove_back_edges(e);
            }
        }
        true
    }

    fn sign(&mut self, e: usize) -> i64 {
        let mut old: HashMap<usize, usize> = HashMap::new();
        let mut dfs = vec![e];
        while let Some(x) = dfs.pop() {
            self.ticker.tick();
            if self.reference[x] != NONE {
                dfs.push(x);
                dfs.push(self.reference[x]);
                old.insert(x, self.reference[x]);
                self.reference[x] = NONE;
            } else if let Some(&r) = old.get(&x) {
                self.side[x] *= self.side[r];
            }
        }
        self.side[e]
    }

    // A nesting depth is twice a DFS height plus at most one, possibly negated.
    // Edge IDs follow discovery order, so a stable global sort preserves each row's ties.
    fn order_edges(&mut self) {
        let offset = 2 * self.adj.len();
        let mut edges: Vec<_> = (0..self.from.len()).collect();
        bucket_sort(&mut edges, 2 * offset, |&e| {
            #[cfg(test)]
            {
                self.depth_reads += 1;
            }
            (self.depth[e] + offset as i64) as usize
        });
        for row in &mut self.ordered {
            row.clear();
        }
        for e in edges {
            self.ordered[self.from[e]].push(e);
        }
    }

    /// The orientation and testing phases: whether the graph is planar. Leaves the depth-first
    /// search roots in `roots` for [`Lr::run`].
    fn planar(&mut self, roots: &mut Vec<usize>) -> bool {
        let n = self.adj.len();
        let m: usize = self.adj.iter().map(Vec::len).sum::<usize>() / 2;
        if n > 2 && m > 3 * n - 6 {
            return false;
        }
        let mut ind = vec![0usize; n];
        let mut resume = vec![false; n];
        for v in 0..n {
            if self.height[v] == NONE {
                self.height[v] = 0;
                roots.push(v);
                self.orient(v, &mut ind, &mut resume);
            }
        }
        let edges = self.from.len();
        self.reference = vec![NONE; edges];
        self.side = vec![1; edges];
        self.bottom = vec![0; edges];
        self.lowpt_edge = vec![NONE; edges];
        self.order_edges();
        ind.fill(0);
        roots
            .iter()
            .all(|&root| self.test(root, &mut ind, &mut resume))
    }

    /// Runs the test; returns the embedding when planar.
    fn run(mut self) -> Option<Rotation> {
        let n = self.adj.len();
        let mut roots = Vec::new();
        if !self.planar(&mut roots) {
            return None;
        }
        for v in 0..n {
            for i in 0..self.out[v].len() {
                let e = self.out[v][i];
                let s = self.sign(e);
                self.depth[e] *= s;
            }
        }
        let mut rot = Rotation::new(n);
        self.order_edges();
        for v in 0..n {
            let mut previous: Option<usize> = None;
            for &e in &self.ordered[v] {
                self.ticker.tick();
                rot.add(v, self.to[e], None, previous);
                previous = Some(self.to[e]);
            }
        }
        let mut left_ref = vec![NONE; n];
        let mut right_ref = vec![NONE; n];
        let mut ind = vec![0usize; n];
        for &root in &roots {
            let mut dfs = vec![root];
            while let Some(v) = dfs.pop() {
                while ind[v] < self.ordered[v].len() {
                    self.ticker.tick();
                    let ei = self.ordered[v][ind[v]];
                    ind[v] += 1;
                    let w = self.to[ei];
                    if ei == self.parent[w] {
                        rot.add_first(w, v);
                        left_ref[v] = w;
                        right_ref[v] = w;
                        dfs.push(v);
                        dfs.push(w);
                        break;
                    } else if self.side[ei] == 1 {
                        rot.add(w, v, None, Some(right_ref[w]));
                    } else {
                        rot.add(w, v, Some(left_ref[w]), None);
                        left_ref[w] = v;
                    }
                }
            }
        }
        Some(rot)
    }
}

/// Simple undirected neighbor lists without self-loops, in the order NetworkX builds them from
/// the edge list (`u` in ID order, then its out-neighbors): ascending for undirected graphs;
/// for directed ones, a neighbor reached by an arc from an earlier node comes first.
fn simple_lists(g: &Frozen) -> Vec<Vec<usize>> {
    let n = g.n();
    if !g.directed {
        return (0..n)
            .map(|v| {
                g.out(v)
                    .iter()
                    .map(|&u| u as usize)
                    .filter(|&u| u != v)
                    .collect()
            })
            .collect();
    }
    let mut lists: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut seen: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
    for u in 0..n {
        for &v in g.out(u) {
            let v = v as usize;
            if u != v && seen.insert((u.min(v), u.max(v))) {
                lists[u].push(v);
                lists[v].push(u);
            }
        }
    }
    lists
}

/// Whether the graph is planar (left-right test, `O(n + m)`).
pub fn is_planar(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    let adj = simple_lists(&g);
    Ok(Lr::new(&adj).planar(&mut Vec::new()))
}

/// Planarity certificate of [`check_planarity`].
#[derive(Clone, Debug, PartialEq)]
pub enum Planarity {
    /// A planar embedding: every node's neighbors in clockwise order.
    Planar(NodeMap<Vec<std::sync::Arc<str>>>),
    /// A non-planar graph, with a Kuratowski subgraph (a subdivision of K5 or K3,3) as sorted
    /// edges when one was requested.
    NonPlanar(Option<Vec<Edge>>),
}

/// The left-right planarity test with a certificate, as NetworkX's `check_planarity`: a planar
/// embedding (clockwise neighbor orders, identical to NetworkX's `PlanarEmbedding.get_data()`
/// for the same node order) or, with `counterexample`, a Kuratowski subgraph found by deleting
/// every edge whose removal keeps the graph non-planar (`O(m (n + m))`).
pub fn check_planarity(snapshot: &Snapshot, counterexample: bool) -> Result<Planarity> {
    let g = snapshot.frozen();
    let adj = simple_lists(&g);
    if let Some(rot) = Lr::new(&adj).run() {
        return Ok(Planarity::Planar(to_map(
            &g,
            (0..g.n()).map(|v| (v, rot.order(v).into_iter().map(|u| g.id(u)).collect())),
        )));
    }

    if !counterexample {
        return Ok(Planarity::NonPlanar(None));
    }
    // NetworkX's get_counterexample: a re-added edge moves to the end of both neighbor lists.
    let mut lists = adj.clone();
    let mut kept: Vec<(usize, usize)> = Vec::new();
    for u in 0..g.n() {
        let snapshot_nbrs = lists[u].clone();
        for v in snapshot_nbrs {
            poll();
            if !lists[u].contains(&v) {
                continue;
            }
            lists[u].retain(|&x| x != v);
            lists[v].retain(|&x| x != u);
            if Lr::new(&lists).planar(&mut Vec::new()) {
                lists[u].push(v);
                lists[v].push(u);
                kept.push((u.min(v), u.max(v)));
            }
        }
    }
    kept.sort_unstable();
    kept.dedup();
    Ok(Planarity::NonPlanar(Some(
        kept.into_iter().map(|(u, v)| to_edge(&g, u, v)).collect(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffled_fan_nesting_order_takes_linear_key_reads() {
        for n in [127, 1021] {
            let path: Vec<_> = (0..n).map(|i| i * 71 % n).collect();
            let mut adj = vec![Vec::new(); n + 1];
            for edge in path.windows(2) {
                adj[edge[0]].push(edge[1]);
                adj[edge[1]].push(edge[0]);
            }
            for v in 0..n {
                adj[v].push(n);
                adj[v].sort_unstable();
                adj[n].push(v);
            }
            let mut lr = Lr::new(&adj);
            assert!(lr.planar(&mut Vec::new()));
            let hub: Vec<_> = lr.ordered[n].iter().map(|&e| lr.to[e]).collect();
            assert_eq!(hub, path[..n - 1]);
            assert!(lr.depth_reads > 0 && lr.depth_reads <= 2 * (2 * n - 1));
        }
    }
}

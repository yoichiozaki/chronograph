//! Matchings: maximum-weight (and maximum-cardinality) matching in general graphs by Edmonds'
//! blossom algorithm in Galil's primal–dual form (`O(n^3)`), minimum-weight perfect-cardinality
//! matching, greedy maximal matching, matching checks and minimum edge covers.
//!
//! The blossom implementation follows the classical array formulation (vertex duals and
//! blossom duals pre-multiplied by two so that integer weights stay integral) and uses explicit
//! work lists instead of recursion, so deeply nested blossoms cannot exhaust the stack.

use std::collections::BTreeSet;

use super::frozen::Frozen;
use super::{Edge, require_undirected, to_edge};
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

const NIL: usize = usize::MAX;

/// State of the primal–dual blossom algorithm over vertices `0..n` and edges `(i, j, w)`.
struct Blossoms {
    n: usize,
    edges: Vec<(usize, usize, i128)>,
    /// `endpoint[p]`: vertex at endpoint `p` (edge `p / 2`, side `p % 2`).
    endpoint: Vec<usize>,
    /// Remote endpoints of the edges incident to each vertex.
    neighbend: Vec<Vec<usize>>,
    /// Remote endpoint of the matched edge of each vertex, or NIL.
    mate: Vec<usize>,
    label: Vec<u8>,
    labelend: Vec<usize>,
    inblossom: Vec<usize>,
    blossomparent: Vec<usize>,
    blossomchilds: Vec<Vec<usize>>,
    blossombase: Vec<usize>,
    blossomendps: Vec<Vec<usize>>,
    bestedge: Vec<usize>,
    blossombestedges: Vec<Option<Vec<usize>>>,
    unusedblossoms: Vec<usize>,
    dualvar: Vec<i128>,
    allowedge: Vec<bool>,
    queue: Vec<usize>,
    ticker: Ticker,
}

impl Blossoms {
    fn new(n: usize, edges: Vec<(usize, usize, i128)>) -> Self {
        let maxweight = edges.iter().map(|e| e.2).max().unwrap_or(0).max(0);
        let endpoint: Vec<usize> = (0..2 * edges.len())
            .map(|p| {
                if p % 2 == 0 {
                    edges[p / 2].0
                } else {
                    edges[p / 2].1
                }
            })
            .collect();
        let ticker = Ticker::new();
        let mut neighbend = vec![Vec::new(); n];
        for (k, &(i, j, _)) in edges.iter().enumerate() {
            ticker.tick();
            neighbend[i].push(2 * k + 1);
            neighbend[j].push(2 * k);
        }
        let mut blossombase: Vec<usize> = (0..n).collect();
        blossombase.extend(std::iter::repeat_n(NIL, n));
        let mut dualvar = vec![maxweight; n];
        dualvar.extend(std::iter::repeat_n(0, n));
        let m = edges.len();
        Blossoms {
            n,
            endpoint,
            neighbend,
            mate: vec![NIL; n],
            label: vec![0; 2 * n],
            labelend: vec![NIL; 2 * n],
            inblossom: (0..n).collect(),
            blossomparent: vec![NIL; 2 * n],
            blossomchilds: vec![Vec::new(); 2 * n],
            blossombase,
            blossomendps: vec![Vec::new(); 2 * n],
            bestedge: vec![NIL; 2 * n],
            blossombestedges: vec![None; 2 * n],
            unusedblossoms: (n..2 * n).rev().collect(),
            dualvar,
            allowedge: vec![false; m],
            queue: Vec::new(),
            ticker,
            edges,
        }
    }

    fn slack(&self, k: usize) -> i128 {
        let (i, j, w) = self.edges[k];
        self.dualvar[i] + self.dualvar[j] - 2 * w
    }

    fn leaves(&self, b: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack = vec![b];
        while let Some(t) = stack.pop() {
            if t < self.n {
                out.push(t);
            } else {
                stack.extend(self.blossomchilds[t].iter().rev());
            }
        }
        self.ticker.tick_by(1 + out.len() / 16);
        out
    }

    fn assign_label(&mut self, w: usize, t: u8, p: usize) {
        // Iterative form of the recursion T-label -> S-label of the mate.
        let (mut w, mut t, mut p) = (w, t, p);
        loop {
            let b = self.inblossom[w];
            self.label[w] = t;
            self.label[b] = t;
            self.labelend[w] = p;
            self.labelend[b] = p;
            self.bestedge[w] = NIL;
            self.bestedge[b] = NIL;
            if t == 1 {
                let leaves = self.leaves(b);
                self.queue.extend(leaves);
                return;
            }
            let base = self.blossombase[b];
            let m = self.mate[base];
            w = self.endpoint[m];
            t = 1;
            p = m ^ 1;
        }
    }

    fn scan_blossom(&mut self, v: usize, w: usize) -> usize {
        let mut path = Vec::new();
        let mut base = NIL;
        let (mut v, mut w) = (v, w);
        while v != NIL || w != NIL {
            let mut b = self.inblossom[v];
            if self.label[b] & 4 != 0 {
                base = self.blossombase[b];
                break;
            }
            path.push(b);
            self.label[b] = 5;
            if self.labelend[b] == NIL {
                v = NIL;
            } else {
                v = self.endpoint[self.labelend[b]];
                b = self.inblossom[v];
                v = self.endpoint[self.labelend[b]];
            }
            if w != NIL {
                std::mem::swap(&mut v, &mut w);
            }
        }
        for b in path {
            self.label[b] = 1;
        }
        base
    }

    fn add_blossom(&mut self, base: usize, k: usize) {
        let (mut v, mut w, _) = self.edges[k];
        let bb = self.inblossom[base];
        let mut bv = self.inblossom[v];
        let mut bw = self.inblossom[w];
        let Some(b) = self.unusedblossoms.pop() else {
            return;
        };
        self.blossombase[b] = base;
        self.blossomparent[b] = NIL;
        self.blossomparent[bb] = b;
        let mut path = Vec::new();
        let mut endps = Vec::new();
        while bv != bb {
            self.blossomparent[bv] = b;
            path.push(bv);
            endps.push(self.labelend[bv]);
            v = self.endpoint[self.labelend[bv]];
            bv = self.inblossom[v];
        }
        path.push(bb);
        path.reverse();
        endps.reverse();
        endps.push(2 * k);
        while bw != bb {
            self.blossomparent[bw] = b;
            path.push(bw);
            endps.push(self.labelend[bw] ^ 1);
            w = self.endpoint[self.labelend[bw]];
            bw = self.inblossom[w];
        }
        self.label[b] = 1;
        self.labelend[b] = self.labelend[bb];
        self.dualvar[b] = 0;
        self.blossomchilds[b] = path.clone();
        self.blossomendps[b] = endps;
        for leaf in self.leaves(b) {
            if self.label[self.inblossom[leaf]] == 2 {
                self.queue.push(leaf);
            }
            self.inblossom[leaf] = b;
        }
        let mut bestedgeto = vec![NIL; 2 * self.n];
        self.ticker.tick_by(1 + self.n / 16);
        for &bv in &path {
            let lists: Vec<Vec<usize>> = match self.blossombestedges[bv].take() {
                Some(list) => vec![list],
                None => self
                    .leaves(bv)
                    .into_iter()
                    .map(|x| self.neighbend[x].iter().map(|&p| p / 2).collect())
                    .collect(),
            };
            for list in lists {
                self.ticker.tick_by(1 + list.len() / 16);
                for k in list {
                    let (mut i, mut j, _) = self.edges[k];
                    if self.inblossom[j] == b {
                        std::mem::swap(&mut i, &mut j);
                    }
                    let _ = i;
                    let bj = self.inblossom[j];
                    if bj != b
                        && self.label[bj] == 1
                        && (bestedgeto[bj] == NIL || self.slack(k) < self.slack(bestedgeto[bj]))
                    {
                        bestedgeto[bj] = k;
                    }
                }
            }
            self.bestedge[bv] = NIL;
        }
        let best: Vec<usize> = bestedgeto.into_iter().filter(|&k| k != NIL).collect();
        self.bestedge[b] = NIL;
        for &k in &best {
            if self.bestedge[b] == NIL || self.slack(k) < self.slack(self.bestedge[b]) {
                self.bestedge[b] = k;
            }
        }
        self.blossombestedges[b] = Some(best);
    }

    fn expand_blossom(&mut self, b: usize, endstage: bool) {
        let mut work = vec![b];
        while let Some(b) = work.pop() {
            for s in self.blossomchilds[b].clone() {
                self.blossomparent[s] = NIL;
                if s < self.n {
                    self.inblossom[s] = s;
                } else if endstage && self.dualvar[s] == 0 {
                    work.push(s);
                } else {
                    for leaf in self.leaves(s) {
                        self.inblossom[leaf] = s;
                    }
                }
            }
            if !endstage && self.label[b] == 2 {
                self.relabel_expanded(b);
            }
            self.label[b] = 0;
            self.labelend[b] = NIL;
            self.blossomchilds[b].clear();
            self.blossomendps[b].clear();
            self.blossombase[b] = NIL;
            self.blossombestedges[b] = None;
            self.bestedge[b] = NIL;
            self.unusedblossoms.push(b);
        }
    }

    /// Relabels the children of an expanded T-blossom along the even path from the entry
    /// child to the base.
    fn relabel_expanded(&mut self, b: usize) {
        let childs = self.blossomchilds[b].clone();
        let endps = self.blossomendps[b].clone();
        let len = childs.len() as isize;
        let at = |j: isize| -> usize { ((j % len + len) % len) as usize };
        let entrychild = self.inblossom[self.endpoint[self.labelend[b] ^ 1]];
        let Some(pos) = childs.iter().position(|&c| c == entrychild) else {
            return;
        };
        let mut j = pos as isize;
        let (jstep, endptrick): (isize, isize) = if j & 1 == 1 {
            j -= len;
            (1, 0)
        } else {
            (-1, 1)
        };
        let mut p = self.labelend[b];
        while j != 0 {
            self.label[self.endpoint[p ^ 1]] = 0;
            let q = endps[at(j - endptrick)] ^ (endptrick as usize) ^ 1;
            self.label[self.endpoint[q]] = 0;
            self.assign_label(self.endpoint[p ^ 1], 2, p);
            self.allowedge[endps[at(j - endptrick)] / 2] = true;
            j += jstep;
            p = endps[at(j - endptrick)] ^ (endptrick as usize);
            self.allowedge[p / 2] = true;
            j += jstep;
        }
        let bv = childs[at(j)];
        let x = self.endpoint[p ^ 1];
        self.label[x] = 2;
        self.label[bv] = 2;
        self.labelend[x] = p;
        self.labelend[bv] = p;
        self.bestedge[bv] = NIL;
        j += jstep;
        while childs[at(j)] != entrychild {
            let bv = childs[at(j)];
            if self.label[bv] == 1 {
                j += jstep;
                continue;
            }
            let leaves = self.leaves(bv);
            if let Some(&v) = leaves.iter().find(|&&v| self.label[v] != 0) {
                self.label[v] = 0;
                let mb = self.mate[self.blossombase[bv]];
                self.label[self.endpoint[mb]] = 0;
                let le = self.labelend[v];
                self.assign_label(v, 2, le);
            }
            j += jstep;
        }
    }

    fn augment_blossom(&mut self, b: usize, v: usize) {
        // Sub-blossom augmentations commute with the parent's updates, so they are queued.
        let mut work = vec![(b, v)];
        while let Some((b, v)) = work.pop() {
            let mut t = v;
            while self.blossomparent[t] != b {
                t = self.blossomparent[t];
            }
            if t >= self.n {
                work.push((t, v));
            }
            let childs = self.blossomchilds[b].clone();
            let endps = self.blossomendps[b].clone();
            self.ticker.tick_by(1 + childs.len() / 4);
            let len = childs.len() as isize;
            let at = |j: isize| -> usize { ((j % len + len) % len) as usize };
            let Some(i) = childs.iter().position(|&c| c == t) else {
                continue;
            };
            let mut j = i as isize;
            let (jstep, endptrick): (isize, isize) = if j & 1 == 1 {
                j -= len;
                (1, 0)
            } else {
                (-1, 1)
            };
            while j != 0 {
                j += jstep;
                let t1 = childs[at(j)];
                let p = endps[at(j - endptrick)] ^ (endptrick as usize);
                if t1 >= self.n {
                    work.push((t1, self.endpoint[p]));
                }
                j += jstep;
                let t2 = childs[at(j)];
                if t2 >= self.n {
                    work.push((t2, self.endpoint[p ^ 1]));
                }
                self.mate[self.endpoint[p]] = p ^ 1;
                self.mate[self.endpoint[p ^ 1]] = p;
            }
            let mut rotated = childs[i..].to_vec();
            rotated.extend_from_slice(&childs[..i]);
            let mut rot_endps = endps[i..].to_vec();
            rot_endps.extend_from_slice(&endps[..i]);
            self.blossomchilds[b] = rotated;
            self.blossomendps[b] = rot_endps;
            self.blossombase[b] = v;
        }
    }

    fn augment_matching(&mut self, k: usize) {
        let (v, w, _) = self.edges[k];
        for (s0, p0) in [(v, 2 * k + 1), (w, 2 * k)] {
            let (mut s, mut p) = (s0, p0);
            loop {
                let bs = self.inblossom[s];
                if bs >= self.n {
                    self.augment_blossom(bs, s);
                }
                self.mate[s] = p;
                if self.labelend[bs] == NIL {
                    break;
                }
                let t = self.endpoint[self.labelend[bs]];
                let bt = self.inblossom[t];
                s = self.endpoint[self.labelend[bt]];
                let j = self.endpoint[self.labelend[bt] ^ 1];
                if bt >= self.n {
                    self.augment_blossom(bt, j);
                }
                self.mate[j] = self.labelend[bt];
                p = self.labelend[bt] ^ 1;
            }
        }
    }

    fn solve(&mut self, maxcardinality: bool) {
        let n = self.n;
        if self.edges.is_empty() {
            return;
        }
        for _ in 0..n {
            self.ticker.tick_by(1 + n / 8 + self.allowedge.len() / 256);
            self.label.iter_mut().for_each(|x| *x = 0);
            self.bestedge.iter_mut().for_each(|x| *x = NIL);
            for b in n..2 * n {
                self.blossombestedges[b] = None;
            }
            self.allowedge.iter_mut().for_each(|x| *x = false);
            self.queue.clear();
            for v in 0..n {
                if self.mate[v] == NIL && self.label[self.inblossom[v]] == 0 {
                    self.assign_label(v, 1, NIL);
                }
            }
            let mut augmented = false;
            loop {
                while !augmented {
                    let Some(v) = self.queue.pop() else { break };
                    self.ticker.tick();
                    for idx in 0..self.neighbend[v].len() {
                        self.ticker.tick();
                        let p = self.neighbend[v][idx];
                        let k = p / 2;
                        let w = self.endpoint[p];
                        if self.inblossom[v] == self.inblossom[w] {
                            continue;
                        }
                        let mut kslack = 0;
                        if !self.allowedge[k] {
                            kslack = self.slack(k);
                            if kslack <= 0 {
                                self.allowedge[k] = true;
                            }
                        }
                        if self.allowedge[k] {
                            if self.label[self.inblossom[w]] == 0 {
                                self.assign_label(w, 2, p ^ 1);
                            } else if self.label[self.inblossom[w]] == 1 {
                                let base = self.scan_blossom(v, w);
                                if base != NIL {
                                    self.add_blossom(base, k);
                                } else {
                                    self.augment_matching(k);
                                    augmented = true;
                                    break;
                                }
                            } else if self.label[w] == 0 {
                                self.label[w] = 2;
                                self.labelend[w] = p ^ 1;
                            }
                        } else if self.label[self.inblossom[w]] == 1 {
                            let b = self.inblossom[v];
                            if self.bestedge[b] == NIL || kslack < self.slack(self.bestedge[b]) {
                                self.bestedge[b] = k;
                            }
                        } else if self.label[w] == 0
                            && (self.bestedge[w] == NIL || kslack < self.slack(self.bestedge[w]))
                        {
                            self.bestedge[w] = k;
                        }
                    }
                }
                if augmented {
                    break;
                }
                self.ticker.tick_by(1 + n / 8);
                // Dual adjustment: the four kinds of delta (Galil).
                let mut deltatype = 0u8;
                let mut delta: i128 = 0;
                let mut deltaedge = NIL;
                let mut deltablossom = NIL;
                if !maxcardinality {
                    deltatype = 1;
                    delta = self.dualvar[..n].iter().copied().min().unwrap_or(0);
                }
                for v in 0..n {
                    if self.label[self.inblossom[v]] == 0 && self.bestedge[v] != NIL {
                        let d = self.slack(self.bestedge[v]);
                        if deltatype == 0 || d < delta {
                            delta = d;
                            deltatype = 2;
                            deltaedge = self.bestedge[v];
                        }
                    }
                }
                for b in 0..2 * n {
                    if self.blossomparent[b] == NIL
                        && self.label[b] == 1
                        && self.bestedge[b] != NIL
                        && (b < n || self.blossombase[b] != NIL)
                    {
                        let d = self.slack(self.bestedge[b]) / 2;
                        if deltatype == 0 || d < delta {
                            delta = d;
                            deltatype = 3;
                            deltaedge = self.bestedge[b];
                        }
                    }
                }
                for b in n..2 * n {
                    if self.blossombase[b] != NIL
                        && self.blossomparent[b] == NIL
                        && self.label[b] == 2
                        && (deltatype == 0 || self.dualvar[b] < delta)
                    {
                        delta = self.dualvar[b];
                        deltatype = 4;
                        deltablossom = b;
                    }
                }
                if deltatype == 0 {
                    deltatype = 1;
                    delta = self.dualvar[..n].iter().copied().min().unwrap_or(0).max(0);
                }
                for v in 0..n {
                    match self.label[self.inblossom[v]] {
                        1 => self.dualvar[v] -= delta,
                        2 => self.dualvar[v] += delta,
                        _ => {}
                    }
                }
                for b in n..2 * n {
                    if self.blossombase[b] != NIL && self.blossomparent[b] == NIL {
                        match self.label[b] {
                            1 => self.dualvar[b] += delta,
                            2 => self.dualvar[b] -= delta,
                            _ => {}
                        }
                    }
                }
                match deltatype {
                    1 => break,
                    2 => {
                        self.allowedge[deltaedge] = true;
                        let (mut i, mut j, _) = self.edges[deltaedge];
                        if self.label[self.inblossom[i]] == 0 {
                            std::mem::swap(&mut i, &mut j);
                        }
                        let _ = j;
                        self.queue.push(i);
                    }
                    3 => {
                        self.allowedge[deltaedge] = true;
                        let (i, _, _) = self.edges[deltaedge];
                        self.queue.push(i);
                    }
                    _ => self.expand_blossom(deltablossom, false),
                }
            }
            if !augmented {
                break;
            }
            for b in n..2 * n {
                if self.blossomparent[b] == NIL
                    && self.blossombase[b] != NIL
                    && self.label[b] == 1
                    && self.dualvar[b] == 0
                {
                    self.expand_blossom(b, true);
                }
            }
        }
    }

    /// Matched pairs `(u, v)` with `u < v`.
    fn pairs(&self) -> Vec<(usize, usize)> {
        (0..self.n)
            .filter(|&v| self.mate[v] != NIL)
            .map(|v| (v, self.endpoint[self.mate[v]]))
            .filter(|&(u, v)| u < v)
            .collect()
    }
}

fn matching_edges(g: &Frozen, pairs: Vec<(usize, usize)>) -> Vec<Edge> {
    pairs.into_iter().map(|(u, v)| to_edge(g, u, v)).collect()
}

/// Maximum-weight matching of an undirected graph (Edmonds' blossom algorithm, `O(n^3)`): a set
/// of disjoint edges of largest total weight; with `maxcardinality`, the largest weight among
/// matchings of maximum cardinality. Weights are 1 when not `weighted`. Self-loops are ignored.
/// Edges `(u, v)` with `u <= v`, sorted.
pub fn max_weight_matching(
    snapshot: &Snapshot,
    maxcardinality: bool,
    weighted: bool,
) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let edges: Vec<(usize, usize, i128)> = g
        .edge_list()
        .into_iter()
        .filter(|&(u, v, _)| u != v)
        .map(|(u, v, w)| (u, v, if weighted { i128::from(w) } else { 1 }))
        .collect();
    let mut b = Blossoms::new(g.n(), edges);
    b.solve(maxcardinality);
    Ok(matching_edges(&g, b.pairs()))
}

/// Minimum-weight matching among the matchings of maximum cardinality (weights `w` replaced by
/// `W + 1 - w` for the largest weight `W`, as in NetworkX). Undirected graphs only.
pub fn min_weight_matching(snapshot: &Snapshot, weighted: bool) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let edges: Vec<(usize, usize, i128)> = g
        .edge_list()
        .into_iter()
        .filter(|&(u, v, _)| u != v)
        .map(|(u, v, w)| (u, v, if weighted { i128::from(w) } else { 1 }))
        .collect();
    Ok(matching_edges(&g, min_weight_pairs(g.n(), edges)))
}

/// [`min_weight_matching`] on vertices `0..n` and edges `(u, v, w)` with `u < v` and
/// `0 <= w < 2^120`, for weights wider than an edge weight (such as metric-closure distances):
/// the matched pairs `(u, v)` with `u < v`.
pub(crate) fn min_weight_pairs(n: usize, edges: Vec<(usize, usize, i128)>) -> Vec<(usize, usize)> {
    let top = edges.iter().map(|e| e.2).max().unwrap_or(0) + 1;
    let edges = edges.into_iter().map(|(u, v, w)| (u, v, top - w)).collect();
    let mut b = Blossoms::new(n, edges);
    b.solve(true);
    b.pairs()
}

/// Greedy maximal matching: edges in ID order, each taken when both endpoints are free.
/// Undirected graphs only.
pub fn maximal_matching(snapshot: &Snapshot) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut used = vec![false; g.n()];
    let mut out = Vec::new();
    for (u, v, _) in g.edge_list() {
        if u != v && !used[u] && !used[v] {
            used[u] = true;
            used[v] = true;
            out.push((u, v));
        }
    }
    Ok(matching_edges(&g, out))
}

/// Resolves and validates a proposed matching: `Ok(None)` if it is not a matching (a missing
/// edge, a self-loop or a shared node), `Err` for unknown nodes.
fn as_matching(g: &Frozen, matching: &[(&str, &str)]) -> Result<Option<Vec<bool>>> {
    let mut covered = vec![false; g.n()];
    for (u, v) in matching {
        let (a, b) = (g.index(u)?, g.index(v)?);
        if a == b || !g.has_edge(a, b) || covered[a] || covered[b] {
            return Ok(None);
        }
        covered[a] = true;
        covered[b] = true;
    }
    Ok(Some(covered))
}

/// Whether the edges form a matching of the graph (existing, non-loop, pairwise disjoint).
pub fn is_matching(snapshot: &Snapshot, matching: &[(&str, &str)]) -> Result<bool> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(as_matching(&g, matching)?.is_some())
}

/// Whether the edges form a matching to which no edge of the graph can be added.
pub fn is_maximal_matching(snapshot: &Snapshot, matching: &[(&str, &str)]) -> Result<bool> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let Some(covered) = as_matching(&g, matching)? else {
        return Ok(false);
    };
    Ok(g.edge_list()
        .into_iter()
        .all(|(u, v, _)| u == v || covered[u] || covered[v]))
}

/// Whether the edges form a matching that covers every node.
pub fn is_perfect_matching(snapshot: &Snapshot, matching: &[(&str, &str)]) -> Result<bool> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(as_matching(&g, matching)?.is_some_and(|c| c.iter().all(|&x| x)))
}

/// Minimum edge cover of an undirected graph: a maximum-cardinality matching plus, for every
/// node it leaves uncovered, the edge to its smallest neighbor. `InvalidArgument` if a node has
/// no incident edge. Edges `(u, v)` with `u <= v`, sorted.
pub fn min_edge_cover(snapshot: &Snapshot) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if (0..g.n()).any(|v| g.degree(v) == 0) {
        return Err(Error::InvalidArgument(
            "a node without edges cannot be covered".into(),
        ));
    }
    let edges: Vec<(usize, usize, i128)> = g
        .edge_list()
        .into_iter()
        .filter(|&(u, v, _)| u != v)
        .map(|(u, v, _)| (u, v, 1))
        .collect();
    let mut b = Blossoms::new(g.n(), edges);
    b.solve(true);
    let mut cover: BTreeSet<(usize, usize)> = b.pairs().into_iter().collect();
    let mut covered = vec![false; g.n()];
    for &(u, v) in &cover {
        covered[u] = true;
        covered[v] = true;
    }
    for v in 0..g.n() {
        if !covered[v] {
            let u = g.out(v)[0] as usize;
            cover.insert((u.min(v), u.max(v)));
        }
    }
    Ok(matching_edges(&g, cover.into_iter().collect()))
}

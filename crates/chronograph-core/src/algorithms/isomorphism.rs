//! Graph isomorphism: a VF2++-style matcher (Jüttner and Madarasi) for isomorphisms, induced
//! subgraph isomorphisms and monomorphisms, plus quick invariant checks. Isomorphism search
//! prunes candidates by joint color refinement of both graphs; nodes are matched in a
//! breadth-first order that keeps each new node adjacent to matched ones. Edge weights must
//! correspond when `weighted`. The worst case is exponential.

use std::collections::HashMap;
use std::sync::Arc;

use super::frozen::{Frozen, NONE};
use super::{NodeMap, to_map};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Isomorphism,
    Induced,
    Monomorphism,
}

fn loop_weight(g: &Frozen, v: usize) -> Option<u64> {
    g.weight(v, v)
}

/// Joint color refinement (1-dimensional Weisfeiler–Leman) of two graphs: comparable colors.
fn refine(a: &Frozen, b: &Frozen, weighted: bool) -> (Vec<u32>, Vec<u32>) {
    let mut table: HashMap<Vec<u64>, u32> = HashMap::new();
    let initial = |g: &Frozen, table: &mut HashMap<Vec<u64>, u32>| -> Vec<u32> {
        (0..g.n())
            .map(|v| {
                let lw = loop_weight(g, v);
                let key = vec![
                    g.inc(v).len() as u64,
                    g.out(v).len() as u64,
                    u64::from(lw.is_some()),
                    if weighted { lw.unwrap_or(0) } else { 0 },
                ];
                let next = table.len() as u32;
                *table.entry(key).or_insert(next)
            })
            .collect()
    };
    let mut ca = initial(a, &mut table);
    let mut cb = initial(b, &mut table);
    let distinct = |c: &[u32], d: &[u32]| {
        let mut all: Vec<u32> = c.iter().chain(d).copied().collect();
        all.sort_unstable();
        all.dedup();
        all.len()
    };
    let mut classes = distinct(&ca, &cb);
    for _ in 0..(a.n() + b.n()) {
        let mut table: HashMap<Vec<u64>, u32> = HashMap::new();
        let round = |g: &Frozen, c: &[u32], table: &mut HashMap<Vec<u64>, u32>| -> Vec<u32> {
            (0..g.n())
                .map(|v| {
                    let mut out: Vec<(u32, u64)> = g
                        .out(v)
                        .iter()
                        .zip(g.out_w(v))
                        .map(|(&u, &w)| (c[u as usize], if weighted { w } else { 0 }))
                        .collect();
                    out.sort_unstable();
                    let mut key = vec![u64::from(c[v]), out.len() as u64];
                    key.extend(out.into_iter().flat_map(|(x, w)| [u64::from(x), w]));
                    if g.directed {
                        let mut inn: Vec<(u32, u64)> = g
                            .inc(v)
                            .iter()
                            .zip(g.inc_w(v))
                            .map(|(&u, &w)| (c[u as usize], if weighted { w } else { 0 }))
                            .collect();
                        inn.sort_unstable();
                        key.push(u64::MAX);
                        key.extend(inn.into_iter().flat_map(|(x, w)| [u64::from(x), w]));
                    }
                    let next = table.len() as u32;
                    *table.entry(key).or_insert(next)
                })
                .collect()
        };
        let na = round(a, &ca, &mut table);
        let nb = round(b, &cb, &mut table);
        let k = distinct(&na, &nb);
        ca = na;
        cb = nb;
        if k == classes {
            break;
        }
        classes = k;
    }
    (ca, cb)
}

/// The unmapped host nodes of every color as circular doubly linked lists in ascending order,
/// each closed by a head after the `n` host nodes. Mapping a node unlinks it and unmapping
/// relinks it, in stack order (dancing links), so the first node of a component walks the free
/// nodes of its color without copying them.
struct FreeLists {
    next: Vec<usize>,
    prev: Vec<usize>,
    heads: HashMap<u32, usize>,
}

impl FreeLists {
    fn new(colors: &[u32]) -> Self {
        let n = colors.len();
        let mut heads: HashMap<u32, usize> = HashMap::new();
        for &c in colors {
            let head = n + heads.len();
            heads.entry(c).or_insert(head);
        }
        let mut next: Vec<usize> = (0..n + heads.len()).collect();
        let mut prev = next.clone();
        for (x, c) in colors.iter().enumerate() {
            let head = heads[c];
            let last = prev[head];
            (next[last], prev[x], next[x], prev[head]) = (x, last, head, x);
        }
        FreeLists { next, prev, heads }
    }

    fn unlink(&mut self, x: usize) {
        let (a, b) = (self.prev[x], self.next[x]);
        self.next[a] = b;
        self.prev[b] = a;
    }

    fn relink(&mut self, x: usize) {
        let (a, b) = (self.prev[x], self.next[x]);
        self.next[a] = x;
        self.prev[b] = x;
    }
}

struct Matcher<'a> {
    p: &'a Frozen,
    h: &'a Frozen,
    mode: Mode,
    weighted: bool,
    pc: Vec<u32>,
    hc: Vec<u32>,
    order: Vec<usize>,
    /// For each order position: an earlier pattern neighbor and whether the arc runs from it.
    parent: Vec<(usize, bool)>,
    map_p: Vec<usize>,
    map_h: Vec<usize>,
}

impl<'a> Matcher<'a> {
    fn new(p: &'a Frozen, h: &'a Frozen, mode: Mode, weighted: bool) -> Self {
        let (pc, hc) = if mode == Mode::Isomorphism {
            refine(p, h, weighted)
        } else {
            (vec![0; p.n()], vec![0; h.n()])
        };
        let mut m = Matcher {
            p,
            h,
            mode,
            weighted,
            pc,
            hc,
            order: Vec::new(),
            parent: Vec::new(),
            map_p: vec![NONE as usize; p.n()],
            map_h: vec![NONE as usize; h.n()],
        };
        m.build_order();
        m
    }

    /// VF2++ processing order: breadth-first from the rarest, highest-degree node of each
    /// component, preferring nodes with more already-ordered neighbors.
    fn build_order(&mut self) {
        let p = self.p;
        let n = p.n();
        let mut freq: HashMap<u32, usize> = HashMap::new();
        for &c in &self.hc {
            *freq.entry(c).or_insert(0) += 1;
        }
        let rarity = |v: usize| freq.get(&self.pc[v]).copied().unwrap_or(0);
        let deg = |v: usize| p.out(v).len() + if p.directed { p.inc(v).len() } else { 0 };
        let mut placed = vec![false; n];
        let mut conn = vec![0usize; n];
        let mut pos = vec![usize::MAX; n];
        let nbrs = |v: usize| -> Vec<usize> {
            p.both(v)
                .into_iter()
                .map(|u| u as usize)
                .filter(|&u| u != v)
                .collect()
        };
        // Components start at their rarest, highest-degree node: the first unplaced one here.
        let mut starts: Vec<usize> = (0..n).collect();
        starts.sort_unstable_by_key(|&v| (rarity(v), std::cmp::Reverse(deg(v)), v));
        let mut starts = starts.into_iter();
        let mut seen = vec![false; n];
        while self.order.len() < n {
            let Some(start) = starts.find(|&v| !placed[v]) else {
                break;
            };
            let mut level = vec![start];
            seen[start] = true;
            while !level.is_empty() {
                let mut pending = level.clone();
                while !pending.is_empty() {
                    let (i, &v) = pending
                        .iter()
                        .enumerate()
                        .max_by_key(|&(_, &v)| {
                            (
                                conn[v],
                                deg(v),
                                std::cmp::Reverse(rarity(v)),
                                std::cmp::Reverse(v),
                            )
                        })
                        .unwrap_or((0, &start));
                    pending.swap_remove(i);
                    placed[v] = true;
                    pos[v] = self.order.len();
                    let parent = nbrs(v)
                        .into_iter()
                        .filter(|&u| pos[u] != usize::MAX && pos[u] < pos[v])
                        .min_by_key(|&u| pos[u]);
                    self.parent.push(match parent {
                        Some(u) => (u, p.has_edge(u, v)),
                        None => (NONE as usize, false),
                    });
                    self.order.push(v);
                    for u in nbrs(v) {
                        conn[u] += 1;
                    }
                }
                let mut next = Vec::new();
                for &v in &level {
                    for u in nbrs(v) {
                        if !seen[u] && !placed[u] {
                            seen[u] = true;
                            next.push(u);
                        }
                    }
                }
                level = next;
            }
        }
    }

    fn compatible(&self, u: usize, x: usize) -> bool {
        let (p, h) = (self.p, self.h);
        let (po, pi) = (p.out(u).len(), p.inc(u).len());
        let (ho, hi) = (h.out(x).len(), h.inc(x).len());
        let (pl, hl) = (loop_weight(p, u), loop_weight(h, x));
        let loops_ok = |strict: bool| match (pl, hl) {
            (None, None) => true,
            (Some(a), Some(b)) => !self.weighted || a == b,
            (None, Some(_)) => !strict,
            (Some(_), None) => false,
        };
        match self.mode {
            Mode::Isomorphism => po == ho && pi == hi && self.pc[u] == self.hc[x] && loops_ok(true),
            Mode::Induced => ho >= po && hi >= pi && loops_ok(true),
            Mode::Monomorphism => ho >= po && hi >= pi && loops_ok(false),
        }
    }

    /// Whether mapping pattern node `u` to host node `x` keeps every edge among mapped nodes
    /// consistent.
    fn feasible(&self, u: usize, x: usize) -> bool {
        let (p, h) = (self.p, self.h);
        let check = |list: &[u32], ws: &[u64], forward: bool| -> Option<usize> {
            let mut count = 0;
            for (&v, &w) in list.iter().zip(ws) {
                let v = v as usize;
                if v == u {
                    continue;
                }
                let y = self.map_p[v];
                if y == NONE as usize {
                    continue;
                }
                count += 1;
                let hw = if forward {
                    h.weight(x, y)
                } else {
                    h.weight(y, x)
                };
                match hw {
                    None => return None,
                    Some(hw) if self.weighted && hw != w => return None,
                    _ => {}
                }
            }
            Some(count)
        };
        let Some(out_p) = check(p.out(u), p.out_w(u), true) else {
            return false;
        };
        let in_p = if p.directed {
            match check(p.inc(u), p.inc_w(u), false) {
                Some(c) => c,
                None => return false,
            }
        } else {
            0
        };
        if self.mode == Mode::Monomorphism {
            return true;
        }
        let mapped = |list: &[u32]| {
            list.iter()
                .filter(|&&y| y as usize != x && self.map_h[y as usize] != NONE as usize)
                .count()
        };
        mapped(h.out(x)) == out_p && (!h.directed || mapped(h.inc(x)) == in_p)
    }

    /// Where level `i` starts: before the free host nodes of its color for the first node of a
    /// component (`usize::MAX` when no host node has the color), else at the start of the
    /// neighbor list of an earlier pattern neighbor's image.
    fn first_cursor(&self, i: usize, free: &FreeLists) -> usize {
        if self.parent[i].0 == NONE as usize {
            let color = self.pc[self.order[i]];
            free.heads.get(&color).copied().unwrap_or(usize::MAX)
        } else {
            0
        }
    }

    /// The next candidate of level `i` after `cursor` (advanced past it): an unmapped,
    /// compatible and feasible host node, in ascending order.
    fn next_candidate(&self, i: usize, cursor: &mut usize, free: &FreeLists) -> Option<usize> {
        let u = self.order[i];
        let (parent, forward) = self.parent[i];
        if parent == NONE as usize {
            if *cursor == usize::MAX {
                return None;
            }
            loop {
                let x = free.next[*cursor];
                // Indices from `h.n()` on are list heads: the end of the list.
                if x >= self.h.n() {
                    return None;
                }
                *cursor = x;
                if self.compatible(u, x) && self.feasible(u, x) {
                    return Some(x);
                }
            }
        }
        let image = self.map_p[parent];
        let list = if forward || !self.h.directed {
            self.h.out(image)
        } else {
            self.h.inc(image)
        };
        while let Some(&x) = list.get(*cursor) {
            *cursor += 1;
            let x = x as usize;
            if self.map_h[x] == NONE as usize && self.compatible(u, x) && self.feasible(u, x) {
                return Some(x);
            }
        }
        None
    }

    /// Runs the search, calling `found` for every complete mapping until it returns false.
    /// Every level keeps only a cursor into its candidates, which are checked when reached.
    fn search(&mut self, mut found: impl FnMut(&[usize]) -> bool) {
        let n = self.order.len();
        if n == 0 {
            found(&self.map_p);
            return;
        }
        if n > self.h.n() {
            return;
        }
        let mut free = FreeLists::new(&self.hc);
        let mut cursors: Vec<usize> = vec![self.first_cursor(0, &free)];
        while let Some(depth) = cursors.len().checked_sub(1) {
            let u = self.order[depth];
            // Undo this level's previous choice before trying the next one.
            let current = self.map_p[u];
            if current != NONE as usize {
                self.map_h[current] = NONE as usize;
                self.map_p[u] = NONE as usize;
                free.relink(current);
            }
            let Some(x) = self.next_candidate(depth, &mut cursors[depth], &free) else {
                cursors.pop();
                continue;
            };
            self.map_p[u] = x;
            self.map_h[x] = u;
            free.unlink(x);
            if depth + 1 == n {
                if !found(&self.map_p) {
                    return;
                }
            } else {
                cursors.push(self.first_cursor(depth + 1, &free));
            }
        }
    }
}

fn same_kind(a: &Frozen, b: &Frozen) -> Result<()> {
    if a.directed == b.directed {
        Ok(())
    } else {
        Err(Error::DirectednessMismatch)
    }
}

fn degree_signature(g: &Frozen) -> Vec<(usize, usize, bool)> {
    let mut s: Vec<(usize, usize, bool)> = (0..g.n())
        .map(|v| (g.inc(v).len(), g.out(v).len(), g.has_self_loop(v)))
        .collect();
    s.sort_unstable();
    s
}

fn mappings(a: &Frozen, b: &Frozen, mode: Mode, weighted: bool, limit: usize) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    if limit == 0 {
        return out;
    }
    if mode == Mode::Isomorphism
        && (a.n() != b.n() || a.edges != b.edges || degree_signature(a) != degree_signature(b))
    {
        return out;
    }
    let mut m = Matcher::new(a, b, mode, weighted);
    if mode == Mode::Isomorphism {
        let mut ca = m.pc.clone();
        let mut cb = m.hc.clone();
        ca.sort_unstable();
        cb.sort_unstable();
        if ca != cb {
            return out;
        }
    }
    m.search(|map| {
        out.push(map.to_vec());
        out.len() < limit
    });
    out
}

fn to_mapping(a: &Frozen, b: &Frozen, map: &[usize]) -> NodeMap<Arc<str>> {
    to_map(a, map.iter().enumerate().map(|(u, &x)| (u, b.id(x))))
}

/// Whether two graphs of the same kind are isomorphic (with equal edge weights when
/// `weighted`). `DirectednessMismatch` for a directed and an undirected graph.
pub fn is_isomorphic(a: &Snapshot, b: &Snapshot, weighted: bool) -> Result<bool> {
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    Ok(!mappings(&ga, &gb, Mode::Isomorphism, weighted, 1).is_empty())
}

/// One isomorphism as `{node of a: node of b}`, `None` if the graphs are not isomorphic.
pub fn find_isomorphism(
    a: &Snapshot,
    b: &Snapshot,
    weighted: bool,
) -> Result<Option<NodeMap<Arc<str>>>> {
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    Ok(mappings(&ga, &gb, Mode::Isomorphism, weighted, 1)
        .first()
        .map(|m| to_mapping(&ga, &gb, m)))
}

/// Isomorphisms `{node of a: node of b}`, at most `limit` (all when `None`); the number can
/// grow factorially (automorphisms).
pub fn all_isomorphisms(
    a: &Snapshot,
    b: &Snapshot,
    weighted: bool,
    limit: Option<usize>,
) -> Result<Vec<NodeMap<Arc<str>>>> {
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    Ok(mappings(
        &ga,
        &gb,
        Mode::Isomorphism,
        weighted,
        limit.unwrap_or(usize::MAX),
    )
    .iter()
    .map(|m| to_mapping(&ga, &gb, m))
    .collect())
}

/// Embeddings of `pattern` into `host` as `{pattern node: host node}`, at most `limit`:
/// induced subgraph isomorphisms (pattern edges exactly the edges among the image) when
/// `induced`, else monomorphisms (pattern edges map to host edges).
pub fn subgraph_isomorphisms(
    host: &Snapshot,
    pattern: &Snapshot,
    induced: bool,
    weighted: bool,
    limit: Option<usize>,
) -> Result<Vec<NodeMap<Arc<str>>>> {
    let (gh, gp) = (host.frozen(), pattern.frozen());
    same_kind(&gh, &gp)?;
    let mode = if induced {
        Mode::Induced
    } else {
        Mode::Monomorphism
    };
    Ok(
        mappings(&gp, &gh, mode, weighted, limit.unwrap_or(usize::MAX))
            .iter()
            .map(|m| to_mapping(&gp, &gh, m))
            .collect(),
    )
}

/// Whether `pattern` embeds into `host` (see [`subgraph_isomorphisms`]).
pub fn is_subgraph_isomorphic(
    host: &Snapshot,
    pattern: &Snapshot,
    induced: bool,
    weighted: bool,
) -> Result<bool> {
    Ok(!subgraph_isomorphisms(host, pattern, induced, weighted, Some(1))?.is_empty())
}

/// Quick necessary conditions for isomorphism: equal sorted degree sequences and, for
/// undirected graphs, equal sorted per-node triangle and maximal-clique counts (NetworkX's
/// `could_be_isomorphic`). False proves non-isomorphism.
pub fn could_be_isomorphic(a: &Snapshot, b: &Snapshot) -> Result<bool> {
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    if ga.n() != gb.n() || degree_signature(&ga) != degree_signature(&gb) {
        return Ok(false);
    }
    if ga.directed {
        return Ok(true);
    }
    let profile = |s: &Snapshot, g: &Frozen| -> Result<Vec<(usize, usize, usize)>> {
        let tri = super::clustering::triangles(s)?;
        let mut cliques = vec![0usize; g.n()];
        for c in super::cliques::maximal_cliques_of(&super::cliques::simple_adj(g)) {
            for v in c {
                cliques[v] += 1;
            }
        }
        let mut p: Vec<(usize, usize, usize)> = (0..g.n())
            .map(|v| (g.degree(v), tri[&g.ids[v]], cliques[v]))
            .collect();
        p.sort_unstable();
        Ok(p)
    };
    Ok(profile(a, &ga)? == profile(b, &gb)?)
}

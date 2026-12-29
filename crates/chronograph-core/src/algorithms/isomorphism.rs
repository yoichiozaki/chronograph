//! Graph isomorphism: a VF2++-style matcher (Jüttner and Madarasi) for isomorphisms, induced
//! subgraph isomorphisms and monomorphisms, plus quick invariant checks. Isomorphism search
//! prunes candidates by joint color refinement of both graphs; nodes are matched in a
//! breadth-first order that keeps each new node adjacent to matched ones. Edge weights must
//! correspond when `weighted`. The worst case is exponential, but what does not need
//! backtracking takes nearly linear time: refinement, the order, and the search as long as every
//! first choice fits.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::ops::Range;
use std::sync::Arc;

use super::frozen::{Frozen, NONE};
use super::{NodeMap, to_map};
use crate::cancel::{self, Large};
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

/// A partition of nodes into color classes, the members of each consecutive in `members`.
struct Classes {
    color: Vec<u32>,
    members: Vec<usize>,
    /// The position of every node in `members`.
    at: Vec<usize>,
    range: Vec<Range<usize>>,
}

impl Classes {
    /// The classes of a coloring with colors `0..k`.
    fn new(color: Vec<u32>, k: usize) -> Self {
        let mut range = vec![0..0; k];
        for &c in &color {
            range[c as usize].end += 1;
        }
        let mut start = 0;
        for r in &mut range {
            let len = r.end;
            *r = start..start;
            start += len;
        }
        let mut members = vec![0; color.len()];
        let mut at = vec![0; color.len()];
        for (v, &c) in color.iter().enumerate() {
            let r = &mut range[c as usize];
            (members[r.end], at[v]) = (v, r.end);
            r.end += 1;
        }
        Classes {
            color,
            members,
            at,
            range,
        }
    }

    fn swap(&mut self, i: usize, j: usize) {
        self.members.swap(i, j);
        self.at[self.members[i]] = i;
        self.at[self.members[j]] = j;
    }

    /// Splits class `c` into the given disjoint groups of its members and the members in none.
    /// The largest part keeps the color; returns the colors of the others. `O(nodes listed)`.
    fn split(&mut self, c: usize, groups: &[&[usize]]) -> Range<usize> {
        let whole = self.range[c].clone();
        let mut end = whole.end;
        let mut parts = Vec::with_capacity(groups.len() + 1);
        for group in groups {
            let last = end;
            for &v in *group {
                end -= 1;
                self.swap(self.at[v], end);
            }
            parts.push(end..last);
        }
        if end > whole.start {
            parts.push(whole.start..end);
        }
        let largest = (0..parts.len())
            .max_by_key(|&i| (parts[i].len(), Reverse(i)))
            .unwrap_or(0);
        self.range[c] = parts.swap_remove(largest);
        let first = self.range.len();
        for part in parts {
            for &v in &self.members[part.clone()] {
                self.color[v] = self.range.len() as u32;
            }
            self.range.push(part);
        }
        first..self.range.len()
    }
}

/// Joint color refinement (1-dimensional Weisfeiler–Leman) of two graphs: the coarsest coloring
/// in which nodes of one color have the same self-loop and, for every color, as many arcs to and
/// from nodes of that color, of the same weights when `weighted`. Returns the colors of both and
/// their number.
///
/// Recoloring all nodes in rounds takes a round per step that a difference travels, half of the
/// nodes on a path. Instead one class at a time splits the others by their arcs to and from it,
/// and of the parts of a class all but the largest have to do so in turn (Hopcroft's rule, for
/// graphs by Cardon and Crochemore), so every node is read `O(log n)` times.
fn refine(a: &Frozen, b: &Frozen, weighted: bool) -> (Vec<u32>, Vec<u32>, usize) {
    let weight = |w: u64| if weighted { w } else { 0 };
    let mut table: HashMap<[u64; 4], u32> = HashMap::new();
    let mut color = Vec::with_capacity(a.n() + b.n());
    for g in [a, b] {
        for v in 0..g.n() {
            let lw = loop_weight(g, v);
            let key = [
                g.inc(v).len() as u64,
                g.out(v).len() as u64,
                u64::from(lw.is_some()),
                weight(lw.unwrap_or(0)),
            ];
            let next = table.len() as u32;
            color.push(*table.entry(key).or_insert(next));
        }
    }
    let mut classes = Classes::new(color, table.len());
    // The classes that have to split the others. One that is split while it waits here keeps its
    // number for its largest part, so all of its parts wait.
    let mut queue: Vec<usize> = (0..classes.range.len()).collect();
    let directions: &[bool] = if a.directed { &[true, false] } else { &[true] };
    // The arcs between the splitting class and other nodes, `(node, weight)`; the nodes and where
    // their arcs are.
    let mut arcs: Vec<(usize, u64)> = Vec::new();
    let mut nodes: Vec<(usize, Range<usize>)> = Vec::new();
    while let Some(c) = queue.pop() {
        // Node `v` of `b` is number `a.n() + v`.
        let splitter = classes.members[classes.range[c].clone()].to_vec();
        for &reverse in directions {
            arcs.clear();
            for &y in &splitter {
                let (g, v, base) = if y < a.n() {
                    (a, y, 0)
                } else {
                    (b, y - a.n(), a.n())
                };
                let (to, w) = g.adj(v, reverse);
                arcs.extend(
                    to.iter()
                        .zip(w)
                        .map(|(&x, &w)| (base + x as usize, weight(w))),
                );
            }
            cancel::sort(&mut arcs);
            nodes.clear();
            for (i, &(x, _)) in arcs.iter().enumerate() {
                match nodes.last_mut() {
                    Some((last, range)) if *last == x => range.end = i + 1,
                    _ => nodes.push((x, i..i + 1)),
                }
            }
            // Nodes of one color with arcs of the same number and weights stay together.
            let kind = |(x, range): &(usize, Range<usize>)| {
                let weights = weighted.then(|| arcs[range.clone()].iter().map(|arc| arc.1));
                (classes.color[*x], range.len(), weights)
            };
            let order = |p: &(usize, Range<usize>), q: &(usize, Range<usize>)| {
                let ((c, n, v), (d, m, w)) = (kind(p), kind(q));
                (c, n)
                    .cmp(&(d, m))
                    .then_with(|| v.into_iter().flatten().cmp(w.into_iter().flatten()))
            };
            cancel::stable_sort_by(&mut nodes, order);
            let listed: Vec<usize> = nodes.iter().map(|(x, _)| *x).collect();
            let mut groups: Vec<(usize, Vec<&[usize]>)> = Vec::new();
            let mut start = 0;
            for i in 1..=nodes.len() {
                if i < nodes.len() && order(&nodes[i - 1], &nodes[i]).is_eq() {
                    continue;
                }
                let color = classes.color[listed[start]] as usize;
                match groups.last_mut() {
                    Some((last, list)) if *last == color => list.push(&listed[start..i]),
                    _ => groups.push((color, vec![&listed[start..i]])),
                }
                start = i;
            }
            for (color, list) in groups {
                if list[0].len() == classes.range[color].len() {
                    continue;
                }
                queue.extend(classes.split(color, &list));
            }
        }
    }
    let k = classes.range.len();
    let mut ca = classes.color;
    let cb = ca.split_off(a.n());
    (ca, cb, k)
}

/// The unmapped host nodes of every color as circular doubly linked lists in ascending order,
/// each closed by a head: node `n + c` for color `c` of `n` host nodes. Mapping a node unlinks it
/// and unmapping relinks it, in stack order (dancing links), so candidates are the free nodes of
/// a color without copying them.
struct FreeLists {
    next: Vec<usize>,
    prev: Vec<usize>,
    /// The number of free nodes of each color.
    count: Vec<usize>,
}

impl FreeLists {
    fn new(colors: &[u32], k: usize) -> Self {
        let n = colors.len();
        let mut count = vec![0; k];
        let mut next: Vec<usize> = (0..n + k).collect();
        let mut prev = next.clone();
        for (x, &c) in colors.iter().enumerate() {
            let head = n + c as usize;
            let last = prev[head];
            (next[last], prev[x], next[x], prev[head]) = (x, last, head, x);
            count[c as usize] += 1;
        }
        FreeLists { next, prev, count }
    }

    fn unlink(&mut self, x: usize, color: u32) {
        let (a, b) = (self.prev[x], self.next[x]);
        self.next[a] = b;
        self.prev[b] = a;
        self.count[color as usize] -= 1;
    }

    fn relink(&mut self, x: usize, color: u32) {
        let (a, b) = (self.prev[x], self.next[x]);
        self.next[a] = x;
        self.prev[b] = x;
        self.count[color as usize] += 1;
    }
}

/// An earlier pattern neighbor of the node at some order position. The candidates of that node
/// are all in one row of the host: the neighbors of the image of `node`.
struct Anchor {
    node: usize,
    /// Whether the pattern arc runs from `node` (then the row lists the arcs out of its image).
    forward: bool,
    /// The last earlier position with this anchor whose node is of the same kind (compatible with
    /// the same host nodes), `NO_POSITION` without one.
    twin: usize,
}

const NO_POSITION: usize = usize::MAX;

/// The candidates of one search level, of which only a position is kept.
struct Level {
    /// The anchor whose row is read, or `None` for the free host nodes of the level's color.
    row: Option<(usize, bool)>,
    /// The next position of the row, or the free node (or list head) read last.
    cursor: usize,
    /// The first position of the row whose node was free and compatible but did not fit. The nodes
    /// before it are mapped or incompatible for as long as this level keeps its choice, so a later
    /// level with the same row and a node of the same kind starts here.
    open: usize,
}

struct Matcher<'a> {
    p: &'a Frozen,
    h: &'a Frozen,
    mode: Mode,
    weighted: bool,
    pc: Vec<u32>,
    hc: Vec<u32>,
    /// Number of colors.
    colors: usize,
    order: Vec<usize>,
    /// The anchors of order position `i` are `anchors[first_anchor[i]..first_anchor[i + 1]]`.
    anchors: Vec<Anchor>,
    first_anchor: Vec<usize>,
    map_p: Vec<usize>,
    map_h: Vec<usize>,
}

impl<'a> Matcher<'a> {
    fn new(p: &'a Frozen, h: &'a Frozen, mode: Mode, weighted: bool) -> Self {
        let (pc, hc, colors) = if mode == Mode::Isomorphism {
            refine(p, h, weighted)
        } else {
            (vec![0; p.n()], vec![0; h.n()], 1)
        };
        let mut m = Matcher {
            p,
            h,
            mode,
            weighted,
            pc,
            hc,
            colors,
            order: Vec::new(),
            anchors: Vec::new(),
            first_anchor: vec![0],
            map_p: vec![NONE as usize; p.n()],
            map_h: vec![NONE as usize; h.n()],
        };
        m.build_order();
        m.build_anchors();
        m
    }

    /// VF2++ processing order: breadth-first from the rarest, highest-degree node of each
    /// component, within a level preferring nodes with more already-ordered neighbors, then of
    /// higher degree, then of rarer color, then the smaller one.
    fn build_order(&mut self) {
        let p = self.p;
        let n = p.n();
        let mut freq = vec![0usize; self.colors];
        for &c in &self.hc {
            freq[c as usize] += 1;
        }
        let rarity = |v: usize| freq[self.pc[v] as usize];
        let deg = |v: usize| p.out(v).len() + if p.directed { p.inc(v).len() } else { 0 };
        let mut placed = vec![false; n];
        let mut conn = vec![0usize; n];
        let key = |v: usize, conn: &[usize]| (conn[v], deg(v), Reverse(rarity(v)), Reverse(v));
        // Components start at their rarest, highest-degree node: the first unplaced one here.
        let mut starts: Vec<usize> = (0..n).collect();
        starts.sort_unstable_by_key(|&v| (rarity(v), Reverse(deg(v)), v));
        let mut seen = vec![false; n];
        for start in starts {
            if placed[start] {
                continue;
            }
            let mut level = vec![start];
            seen[start] = true;
            while !level.is_empty() {
                // A node is queued again whenever a neighbor is placed; older entries are skipped.
                let mut pending: BinaryHeap<_> = level.iter().map(|&v| key(v, &conn)).collect();
                let mut next = Vec::new();
                while let Some((c, _, _, Reverse(v))) = pending.pop() {
                    if placed[v] || c != conn[v] {
                        continue;
                    }
                    placed[v] = true;
                    self.order.push(v);
                    for u in p.both(v) {
                        let u = u as usize;
                        conn[u] += 1;
                        if placed[u] {
                            continue;
                        }
                        if seen[u] {
                            pending.push(key(u, &conn));
                        } else {
                            next.push(u);
                        }
                    }
                }
                next.sort_unstable();
                next.dedup();
                for &u in &next {
                    seen[u] = true;
                }
                level = next;
            }
        }
    }

    /// The earlier neighbors of every order position. An isomorphism maps rows to rows of the same
    /// length, so there the shortest one is known and the others are dropped.
    fn build_anchors(&mut self) {
        let p = self.p;
        let mut position = vec![NO_POSITION; p.n()];
        // What `compatible` reads of a pattern node.
        let kind = |u: usize| {
            (
                p.out(u).len(),
                p.inc(u).len(),
                self.pc[u],
                loop_weight(p, u),
            )
        };
        let mut latest: HashMap<_, usize> = HashMap::new();
        for (i, &u) in self.order.iter().enumerate() {
            let mut rows: Vec<(usize, bool)> = Vec::new();
            for forward in if p.directed {
                &[true, false][..]
            } else {
                &[true]
            } {
                let earlier = p.adj(u, *forward && p.directed).0.iter();
                rows.extend(
                    earlier
                        .map(|&v| (v as usize, *forward))
                        .filter(|&(v, _)| position[v] != NO_POSITION),
                );
            }
            if self.mode == Mode::Isomorphism {
                let shortest = rows
                    .iter()
                    .copied()
                    .min_by_key(|&(v, forward)| (p.adj(v, !forward).0.len(), position[v]));
                rows = shortest.into_iter().collect();
            }
            for (node, forward) in rows {
                let twin = latest.insert((node, forward, kind(u)), i);
                self.anchors.push(Anchor {
                    node,
                    forward,
                    twin: twin.unwrap_or(NO_POSITION),
                });
            }
            self.first_anchor.push(self.anchors.len());
            position[u] = i;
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

    /// The host row of an anchor: the neighbors of its image in the direction of the arc.
    fn row(&self, node: usize, forward: bool) -> &[u32] {
        self.h.adj(self.map_p[node], !forward).0
    }

    /// Level `i` below `levels`: its candidates come from the shortest of its anchors' rows, or
    /// from the free host nodes of its color where these are fewer.
    fn level(&self, i: usize, levels: &[Level], free: &FreeLists) -> Level {
        let color = self.pc[self.order[i]] as usize;
        let mut best = Level {
            row: None,
            cursor: self.h.n() + color,
            open: 0,
        };
        let mut left = free.count[color];
        for a in &self.anchors[self.first_anchor[i]..self.first_anchor[i + 1]] {
            let row = Some((a.node, a.forward));
            let start = match levels.get(a.twin) {
                Some(twin) if twin.row == row => twin.open,
                _ => 0,
            };
            let len = self.row(a.node, a.forward).len() - start;
            if len <= left {
                left = len;
                best = Level {
                    row,
                    cursor: start,
                    open: start,
                };
            }
        }
        best
    }

    /// The next candidate of level `i`: an unmapped, compatible and feasible host node, in
    /// ascending order.
    fn next_candidate(&self, i: usize, level: &mut Level, free: &FreeLists) -> Option<usize> {
        let u = self.order[i];
        let Some((node, forward)) = level.row else {
            loop {
                let x = free.next[level.cursor];
                // Indices from `h.n()` on are list heads: the end of the list.
                if x >= self.h.n() {
                    return None;
                }
                level.cursor = x;
                if self.compatible(u, x) && self.feasible(u, x) {
                    return Some(x);
                }
            }
        };
        let row = self.row(node, forward);
        while let Some(&x) = row.get(level.cursor) {
            let x = x as usize;
            let free = self.map_h[x] == NONE as usize && self.compatible(u, x);
            let found = free && self.feasible(u, x);
            if found == free && level.open == level.cursor {
                level.open += 1;
            }
            level.cursor += 1;
            if found {
                return Some(x);
            }
        }
        None
    }

    /// Runs the search, calling `found` for every complete mapping until it returns false.
    /// Every level keeps only a position in its candidates, which are checked when reached.
    fn search(&mut self, mut found: impl FnMut(&[usize]) -> bool) {
        let n = self.order.len();
        if n == 0 {
            found(&self.map_p);
            return;
        }
        if n > self.h.n() {
            return;
        }
        let mut free = FreeLists::new(&self.hc, self.colors);
        let mut levels = vec![self.level(0, &[], &free)];
        while let Some(depth) = levels.len().checked_sub(1) {
            let u = self.order[depth];
            // Undo this level's previous choice before trying the next one.
            let current = self.map_p[u];
            if current != NONE as usize {
                self.map_h[current] = NONE as usize;
                self.map_p[u] = NONE as usize;
                free.relink(current, self.hc[current]);
                let level = &mut levels[depth];
                if level.row.is_some() {
                    level.open = level.open.min(level.cursor - 1);
                }
            }
            let Some(x) = self.next_candidate(depth, &mut levels[depth], &free) else {
                levels.pop();
                continue;
            };
            self.map_p[u] = x;
            self.map_h[x] = u;
            free.unlink(x, self.hc[x]);
            if depth + 1 == n {
                if !found(&self.map_p) {
                    return;
                }
            } else {
                let next = self.level(depth + 1, &levels, &free);
                levels.push(next);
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
    if limit == 0 {
        return Vec::new();
    }
    if mode == Mode::Isomorphism
        && (a.n() != b.n() || a.edges != b.edges || degree_signature(a) != degree_signature(b))
    {
        return Vec::new();
    }
    let mut m = Matcher::new(a, b, mode, weighted);
    if mode == Mode::Isomorphism {
        let mut ca = m.pc.clone();
        let mut cb = m.hc.clone();
        ca.sort_unstable();
        cb.sort_unstable();
        if ca != cb {
            return Vec::new();
        }
    }
    let mut out = Large::new(Vec::new());
    m.search(|map| {
        out.push(map.to_vec());
        out.len() < limit
    });
    out.into_inner()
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
    let limit = limit.unwrap_or(usize::MAX);
    let found = Large::new(mappings(&ga, &gb, Mode::Isomorphism, weighted, limit));
    Ok(cancel::collect(
        found.iter().map(|m| to_mapping(&ga, &gb, m)),
    ))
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
    let limit = limit.unwrap_or(usize::MAX);
    let found = Large::new(mappings(&gp, &gh, mode, weighted, limit));
    Ok(cancel::collect(
        found.iter().map(|m| to_mapping(&gp, &gh, m)),
    ))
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
///
/// The cliques are counted in `O(n + m)` space and only where degrees and triangles agree, but one
/// by one: their number, and so the time, can grow as `3^(n/3)`.
pub fn could_be_isomorphic(a: &Snapshot, b: &Snapshot) -> Result<bool> {
    let (ga, gb) = (a.frozen(), b.frozen());
    same_kind(&ga, &gb)?;
    if ga.n() != gb.n() || degree_signature(&ga) != degree_signature(&gb) {
        return Ok(false);
    }
    if ga.directed {
        return Ok(true);
    }
    fn sorted<T: Ord>(mut values: Vec<T>) -> Vec<T> {
        values.sort_unstable();
        values
    }
    let local = |s: &Snapshot, g: &Frozen| -> Result<Vec<(usize, usize)>> {
        let tri = super::clustering::triangles(s)?;
        Ok((0..g.n()).map(|v| (g.degree(v), tri[&g.ids[v]])).collect())
    };
    let (la, lb) = (local(a, &ga)?, local(b, &gb)?);
    if sorted(la.clone()) != sorted(lb.clone()) {
        return Ok(false);
    }
    let with_cliques = |g: &Frozen, local: Vec<(usize, usize)>| -> Result<_> {
        let mut cliques = vec![0usize; g.n()];
        super::cliques::visit_maximal_cliques(&super::cliques::simple_adj(g), &mut |c| {
            g.tick();
            for &v in c {
                cliques[v] += 1;
            }
            Ok(())
        })?;
        Ok(sorted(local.into_iter().zip(cliques).collect()))
    };
    Ok(with_cliques(&ga, la)? == with_cliques(&gb, lb)?)
}

#[cfg(test)]
mod tests {
    use super::super::rng::Rng;
    use super::*;
    use crate::graph::Graph;

    /// The same partition by recoloring every node, in rounds until nothing changes, by its own
    /// color and the sorted colors and weights of its arcs in each direction.
    fn rounds(a: &Frozen, b: &Frozen, weighted: bool) -> Vec<usize> {
        type Key = (usize, Option<u64>, [Vec<(usize, u64)>; 2]);
        let weight = |w: u64| if weighted { w } else { 0 };
        let mut color = vec![0; a.n() + b.n()];
        let mut count = 0;
        loop {
            let keys: Vec<Key> = [(a, 0), (b, a.n())]
                .into_iter()
                .flat_map(|(g, base)| (0..g.n()).map(move |v| (g, base, v)))
                .map(|(g, base, v)| {
                    let arcs = [true, false].map(|reverse| {
                        let (to, w) = g.adj(v, reverse);
                        let mut list: Vec<(usize, u64)> = to
                            .iter()
                            .zip(w)
                            .map(|(&x, &w)| (color[base + x as usize], weight(w)))
                            .collect();
                        list.sort_unstable();
                        list
                    });
                    (color[base + v], loop_weight(g, v).map(weight), arcs)
                })
                .collect();
            let mut distinct: Vec<&Key> = keys.iter().collect();
            distinct.sort_unstable();
            distinct.dedup();
            color = keys
                .iter()
                .map(|key| distinct.binary_search(&key).unwrap())
                .collect();
            if distinct.len() == count {
                return color;
            }
            count = distinct.len();
        }
    }

    /// The colors by first occurrence, so that equal partitions are equal lists.
    fn canonical<C: Copy + Eq + std::hash::Hash>(colors: impl Iterator<Item = C>) -> Vec<usize> {
        let mut names = HashMap::new();
        colors
            .map(|c| {
                let next = names.len();
                *names.entry(c).or_insert(next)
            })
            .collect()
    }

    #[test]
    fn refinement_matches_recoloring_in_rounds() {
        let mut rng = Rng::new(311);
        let mut discrete = 0;
        for round in 0..2_000 {
            let (directed, weighted) = (round % 2 == 0, round % 4 < 2);
            let mut random = |n: usize| {
                let names: Vec<String> = (0..n).map(|i| format!("{i:02}")).collect();
                let mut g = Graph::new(directed);
                g.add_nodes(names.iter().map(String::as_str)).unwrap();
                // Sparse, or the splits are over after one step.
                for _ in 0..rng.below(2 * n as u64 + 1) {
                    let (u, v) = (rng.below(n as u64) as usize, rng.below(n as u64) as usize);
                    let _ = g.add_edge(&names[u], &names[v], rng.below(3));
                }
                g.commit("random").frozen()
            };
            let n = 1 + round % 14;
            let (a, b) = (random(n), random(1 + round % 9));
            let (ca, cb, k) = refine(&a, &b, weighted);
            assert!(ca.iter().chain(&cb).all(|&c| (c as usize) < k));
            let got = canonical(ca.iter().chain(&cb));
            assert_eq!(
                got,
                canonical(rounds(&a, &b, weighted).iter()),
                "round {round}"
            );
            assert_eq!(got.iter().max().unwrap() + 1, k);
            discrete += usize::from(k == got.len());
        }
        assert!((100..1_900).contains(&discrete), "{discrete}");
    }

    /// A leaf starts behind the host leaves that its predecessors had to skip. These come back when
    /// a choice is taken back.
    #[test]
    fn leaves_are_matched_in_every_order() {
        let star = super::super::generators::star_graph(5).unwrap();
        for limit in [None, Some(50)] {
            let maps: Vec<Vec<Arc<str>>> = all_isomorphisms(&star, &star, false, limit)
                .unwrap()
                .into_iter()
                .map(|map| map.into_values().collect())
                .collect();
            assert_eq!(maps.len(), limit.unwrap_or(120));
            assert!(maps.is_sorted_by(|a, b| a < b));
        }
    }
}

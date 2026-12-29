//! Degree-preserving edge swaps and the small-world coefficients built on them: double edge
//! swaps, connectivity-preserving swaps, directed three-edge swaps, random and lattice
//! reference graphs (Maslov and Sneppen; Sporns), and the small-world coefficients sigma and
//! omega.
//!
//! Every function returns a new snapshot (or a value) and is seeded. A swapped edge keeps the
//! weight of the edge it replaces.

use std::collections::HashMap;
use std::sync::Arc;

use super::frozen::Frozen;
use super::rng::Rng;
use super::{new_snapshot, require_directed, require_undirected};
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// A mutable simple graph for swapping: neighbor lists (unordered) and an edge set.
struct Swappable {
    directed: bool,
    nbrs: Vec<Vec<usize>>,
    edges: HashMap<(usize, usize), u64>,
    /// Cumulative (total) degrees for sampling nodes proportionally to degree; swaps keep
    /// degrees, so this never changes.
    cumulative: Vec<u64>,
}

impl Swappable {
    fn new(g: &Frozen) -> Swappable {
        let n = g.n();
        let mut nbrs = vec![Vec::new(); n];
        let mut edges = HashMap::new();
        for (u, v, w) in g.edge_list() {
            g.tick();
            nbrs[u].push(v);
            if !g.directed && u != v {
                nbrs[v].push(u);
            }
            edges.insert(Swappable::key(g.directed, u, v), w);
        }
        let mut acc = 0;
        let cumulative = (0..n)
            .map(|v| {
                acc += g.degree(v) as u64;
                acc
            })
            .collect();
        Swappable {
            directed: g.directed,
            nbrs,
            edges,
            cumulative,
        }
    }

    fn key(directed: bool, u: usize, v: usize) -> (usize, usize) {
        if directed || u <= v { (u, v) } else { (v, u) }
    }

    fn has(&self, u: usize, v: usize) -> bool {
        self.edges
            .contains_key(&Swappable::key(self.directed, u, v))
    }

    fn add(&mut self, u: usize, v: usize, w: u64) {
        let previous = self.edges.insert(Swappable::key(self.directed, u, v), w);
        debug_assert!(previous.is_none(), "a swap added an existing edge");
        self.nbrs[u].push(v);
        if !self.directed && u != v {
            self.nbrs[v].push(u);
        }
    }

    fn remove(&mut self, u: usize, v: usize) -> u64 {
        let w = self
            .edges
            .remove(&Swappable::key(self.directed, u, v))
            .unwrap_or(1);
        let drop = |list: &mut Vec<usize>, x: usize| {
            if let Some(i) = list.iter().position(|&y| y == x) {
                list.swap_remove(i);
            }
        };
        drop(&mut self.nbrs[u], v);
        if !self.directed && u != v {
            drop(&mut self.nbrs[v], u);
        }
        w
    }

    /// A node drawn with probability proportional to its degree.
    fn by_degree(&self, rng: &mut Rng) -> usize {
        let total = *self.cumulative.last().unwrap_or(&0);
        let target = rng.below(total.max(1));
        self.cumulative.partition_point(|&c| c <= target)
    }

    fn neighbor(&self, v: usize, rng: &mut Rng) -> Option<usize> {
        let list = &self.nbrs[v];
        (!list.is_empty()).then(|| list[rng.below(list.len() as u64) as usize])
    }

    /// Whether `b` is reachable from `a` (undirected).
    fn connected(&self, a: usize, b: usize) -> bool {
        let mut seen = vec![false; self.nbrs.len()];
        let mut stack = vec![a];
        seen[a] = true;
        let ticker = Ticker::new();
        while let Some(x) = stack.pop() {
            ticker.tick_by(1 + self.nbrs[x].len() / 64);
            if x == b {
                return true;
            }
            for &y in &self.nbrs[x] {
                if !seen[y] {
                    seen[y] = true;
                    stack.push(y);
                }
            }
        }
        false
    }

    fn is_connected(&self) -> bool {
        self.nbrs.is_empty() || {
            let mut seen = vec![false; self.nbrs.len()];
            let mut stack = vec![0];
            seen[0] = true;
            let mut count = 1;
            let ticker = Ticker::new();
            while let Some(x) = stack.pop() {
                ticker.tick_by(1 + self.nbrs[x].len() / 64);
                for &y in &self.nbrs[x] {
                    if !seen[y] {
                        seen[y] = true;
                        count += 1;
                        stack.push(y);
                    }
                }
            }
            count == self.nbrs.len()
        }
    }

    fn snapshot(&self, g: &Frozen, what: &str) -> Result<Snapshot> {
        let mut list: Vec<(&(usize, usize), &u64)> = self.edges.iter().collect();
        cancel::sort(&mut list);
        let edges: Vec<(Arc<str>, Arc<str>, u64)> = list
            .into_iter()
            .map(|(&(u, v), &w)| (g.id(u), g.id(v), w))
            .collect();
        new_snapshot(g.directed, &g.ids, &edges, what)
    }
}

fn check_swappable(g: &Frozen, min_edges: usize) -> Result<()> {
    if g.n() < 4 {
        return Err(Error::InvalidArgument(
            "the graph has fewer than four nodes".into(),
        ));
    }
    if g.edges < min_edges {
        return Err(Error::InvalidArgument(format!(
            "the graph has fewer than {min_edges} edges"
        )));
    }
    Ok(())
}

/// Tries one double edge swap `(u, v), (x, y) -> (u, x), (v, y)` with `u` and `x` drawn by
/// degree and `v`, `y` uniformly among their neighbors; returns the swap if it was applied. Two
/// self-loops (`u == v`, `x == y`) would become the same edge `(u, x)` twice, which a simple
/// graph cannot hold (NetworkX silently keeps one and loses an edge), so they are rejected.
fn try_double_swap(s: &mut Swappable, rng: &mut Rng) -> Option<(usize, usize, usize, usize)> {
    let u = s.by_degree(rng);
    let x = s.by_degree(rng);
    if u == x {
        return None;
    }
    let v = s.neighbor(u, rng)?;
    let y = s.neighbor(x, rng)?;
    if v == y
        || Swappable::key(s.directed, u, x) == Swappable::key(s.directed, v, y)
        || s.has(u, x)
        || s.has(v, y)
    {
        return None;
    }
    let w1 = s.remove(u, v);
    let w2 = s.remove(x, y);
    s.add(u, x, w1);
    s.add(v, y, w2);
    Some((u, v, x, y))
}

fn undo_double_swap(s: &mut Swappable, (u, v, x, y): (usize, usize, usize, usize)) {
    let w1 = s.remove(u, x);
    let w2 = s.remove(v, y);
    s.add(u, v, w1);
    s.add(x, y, w2);
}

/// `nswap` degree-preserving double edge swaps of an undirected graph (as NetworkX's
/// `double_edge_swap`): `(u, v), (x, y)` become `(u, x), (v, y)` when that creates no parallel
/// edge. `InvalidArgument` for fewer than four nodes or two edges or `nswap > max_tries`;
/// `NoConvergence` if `max_tries` attempts do not achieve `nswap` swaps.
pub fn double_edge_swap(
    snapshot: &Snapshot,
    nswap: usize,
    max_tries: usize,
    seed: u64,
) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if nswap > max_tries {
        return Err(Error::InvalidArgument("nswap exceeds max_tries".into()));
    }
    check_swappable(&g, 2)?;
    let mut s = Swappable::new(&g);
    let mut rng = Rng::new(seed);
    let (mut done, mut tries) = (0, 0);
    while done < nswap {
        if try_double_swap(&mut s, &mut rng).is_some() {
            done += 1;
        }
        if tries >= max_tries {
            return Err(Error::NoConvergence(
                u32::try_from(max_tries).unwrap_or(u32::MAX),
            ));
        }
        tries += 1;
    }
    s.snapshot(&g, "double edge swap")
}

/// `nswap` attempted double edge swaps that keep a connected undirected graph connected
/// (Gkantsidis, Mihail and Zegura's windowed check, as NetworkX's
/// `connected_double_edge_swap`). Returns the new snapshot and the number of swaps kept.
/// `InvalidArgument` for fewer than four nodes; `NotConnected` for a disconnected graph.
pub fn connected_double_edge_swap(
    snapshot: &Snapshot,
    nswap: usize,
    seed: u64,
) -> Result<(Snapshot, usize)> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    // With four nodes, too few edges for a swap leave the graph disconnected.
    check_swappable(&g, 0)?;
    let mut s = Swappable::new(&g);
    if !s.is_connected() {
        return Err(super::not_connected(&g));
    }
    let mut rng = Rng::new(seed);
    let (mut attempts, mut kept, mut window) = (0usize, 0usize, 1usize);
    while attempts < nswap {
        let mut wcount = 0;
        let mut swapped = Vec::new();
        if window < 3 {
            let mut fail = false;
            while wcount < window && attempts < nswap {
                let Some(swap) = try_double_swap(&mut s, &mut rng) else {
                    attempts += 1;
                    continue;
                };
                attempts += 1;
                kept += 1;
                if s.connected(swap.0, swap.1) {
                    wcount += 1;
                } else {
                    undo_double_swap(&mut s, swap);
                    kept -= 1;
                    fail = true;
                }
            }
            window = if fail { window.div_ceil(2) } else { window + 1 };
        } else {
            while wcount < window && attempts < nswap {
                if let Some(swap) = try_double_swap(&mut s, &mut rng) {
                    swapped.push(swap);
                    kept += 1;
                }
                attempts += 1;
                wcount += 1;
            }
            if s.is_connected() {
                window += 1;
            } else {
                while let Some(swap) = swapped.pop() {
                    undo_double_swap(&mut s, swap);
                    kept -= 1;
                }
                window = window.div_ceil(2);
            }
        }
    }
    Ok((s.snapshot(&g, "connected double edge swap")?, kept))
}

/// `nswap` degree-preserving three-edge swaps of a directed graph (as NetworkX's
/// `directed_edge_swap`): a path `a -> b -> c -> d` becomes `a -> c -> b -> d`, which keeps
/// every in- and out-degree, when no parallel arc results. `InvalidArgument` for fewer than
/// four nodes or three arcs or `nswap > max_tries`; `NoConvergence` after `max_tries` tries.
pub fn directed_edge_swap(
    snapshot: &Snapshot,
    nswap: usize,
    max_tries: usize,
    seed: u64,
) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    if nswap > max_tries {
        return Err(Error::InvalidArgument("nswap exceeds max_tries".into()));
    }
    check_swappable(&g, 3)?;
    let mut s = Swappable::new(&g);
    let mut rng = Rng::new(seed);
    let (mut done, mut tries) = (0, 0);
    while done < nswap {
        let a = s.by_degree(&mut rng);
        tries += 1;
        if tries > max_tries {
            return Err(Error::NoConvergence(
                u32::try_from(max_tries).unwrap_or(u32::MAX),
            ));
        }
        let Some(b) = s.neighbor(a, &mut rng) else {
            continue;
        };
        if a == b {
            continue;
        }
        let Some(c) = s.neighbor(b, &mut rng) else {
            continue;
        };
        if b == c {
            continue;
        }
        let Some(d) = s.neighbor(c, &mut rng) else {
            continue;
        };
        if c == d {
            continue;
        }
        if !s.has(a, c) && !s.has(b, d) && !s.has(c, b) {
            let w1 = s.remove(a, b);
            let w2 = s.remove(b, c);
            let w3 = s.remove(c, d);
            s.add(a, c, w1);
            s.add(c, b, w2);
            s.add(b, d, w3);
            done += 1;
        }
    }
    s.snapshot(&g, "directed edge swap")
}

/// Shared rewiring loop of the reference graphs: `niter * m` rounds of up to
/// `n * m / (n (n - 1) / 2)` attempts each; a candidate swap `(a, b), (c, d) -> (a, d), (c, b)`
/// of four distinct nodes is applied when `accept` agrees, and undone if `connectivity`
/// requires and it disconnects `a` from `b`. Every draw counts as an attempt, including one
/// whose endpoints coincide (NetworkX draws again without counting it, which never ends on a
/// graph without two disjoint edges, such as a star), so the work is bounded and such a graph
/// comes back unchanged. So does one with fewer than `(n - 1) / 2` edges, whose rounds have no
/// attempts, at once.
fn rewire(
    g: &Frozen,
    niter: usize,
    connectivity: bool,
    seed: u64,
    accept: impl Fn(usize, usize, usize, usize) -> bool,
) -> Result<Snapshot> {
    let mut s = Swappable::new(g);
    let mut rng = Rng::new(seed);
    let (n, m) = (g.n() as u128, g.edges as u128);
    let attempts = (n * m) / (n * n.saturating_sub(1) / 2).max(1);
    let rounds = if attempts == 0 {
        0
    } else {
        (niter as u128).saturating_mul(m)
    };
    for _ in 0..rounds {
        for _ in 0..attempts {
            let a = s.by_degree(&mut rng);
            let c = s.by_degree(&mut rng);
            if a == c {
                continue;
            }
            let (Some(b), Some(d)) = (s.neighbor(a, &mut rng), s.neighbor(c, &mut rng)) else {
                continue;
            };
            if b == a || b == c || b == d || d == a || d == c {
                continue;
            }
            if !s.has(a, d) && !s.has(c, b) && accept(a, b, c, d) {
                let w1 = s.remove(a, b);
                let w2 = s.remove(c, d);
                s.add(a, d, w1);
                s.add(c, b, w2);
                if connectivity && !s.connected(a, b) {
                    let w1 = s.remove(a, d);
                    let w2 = s.remove(c, b);
                    s.add(a, b, w1);
                    s.add(c, d, w2);
                } else {
                    break;
                }
            }
        }
    }
    s.snapshot(g, "reference graph")
}

/// A random reference graph (Maslov and Sneppen) with the same degrees, by `niter * m` rounds
/// of double edge swaps (as NetworkX's `random_reference`), connectivity kept if
/// `connectivity`. Undirected graphs with at least four nodes and two edges. A round makes
/// `floor(2m / (n - 1))` attempts, so a graph with fewer than `(n - 1) / 2` edges comes back
/// unchanged.
pub fn random_reference(
    snapshot: &Snapshot,
    niter: usize,
    connectivity: bool,
    seed: u64,
) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    check_swappable(&g, 2)?;
    rewire(&g, niter, connectivity, seed, |_, _, _, _| true)
}

/// A lattice reference graph (Sporns' latticization, as the Brain Connectivity Toolbox's
/// `latmio_und`): like [`random_reference`], but a swap is only made when the new edges are no
/// longer than the old ones in ring distance over the node order. (NetworkX's
/// `lattice_reference` compares the distances of `(a, c)` and `(b, d)` instead.)
pub fn lattice_reference(
    snapshot: &Snapshot,
    niter: usize,
    connectivity: bool,
    seed: u64,
) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    check_swappable(&g, 2)?;
    let n = g.n();
    let ring = |i: usize, j: usize| {
        let d = i.abs_diff(j);
        d.min(n - d)
    };
    rewire(&g, niter, connectivity, seed, |a, b, c, d| {
        ring(a, b) + ring(c, d) >= ring(a, d) + ring(c, b)
    })
}

/// The small-world coefficient sigma `(C / Cr) / (L / Lr)` (Humphries and Gurney): transitivity
/// `C` and average shortest path length `L` (hops) against their means over `nrand` random
/// reference graphs built with `niter`. Undirected connected graphs; `InvalidArgument` when
/// the references have no triangles (`Cr = 0`), where sigma is undefined.
pub fn sigma(snapshot: &Snapshot, niter: usize, nrand: usize, seed: u64) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if nrand == 0 {
        return Err(Error::InvalidArgument("nrand must be positive".into()));
    }
    let (mut cr, mut lr) = (0.0, 0.0);
    let mut seeds = Rng::new(seed);
    for _ in 0..nrand {
        let r = random_reference(snapshot, niter, true, seeds.next_u64())?;
        cr += super::transitivity(&r)?;
        lr += super::average_shortest_path_length(&r, false)?;
    }
    if cr == 0.0 {
        return Err(Error::InvalidArgument(
            "sigma is undefined: the random reference graphs have no triangles".into(),
        ));
    }
    let (cr, lr) = (cr / nrand as f64, lr / nrand as f64);
    let c = super::transitivity(snapshot)?;
    let l = super::average_shortest_path_length(snapshot, false)?;
    Ok((c / cr) / (l / lr))
}

/// The small-world coefficient omega `Lr / L - C / Cl` (Telesford et al.): `Lr` the mean
/// average shortest path length of `nrand` random references (`2 * niter`), `Cl` the largest
/// average clustering of the graph and `nrand` lattice references (`niter`). Near 0 for small
/// worlds, negative for lattices and positive for random graphs. Undirected connected graphs;
/// `InvalidArgument` when neither the graph nor its lattice references have any clustering
/// (`Cl = 0`), where omega is undefined.
pub fn omega(snapshot: &Snapshot, niter: usize, nrand: usize, seed: u64) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if nrand == 0 {
        return Err(Error::InvalidArgument("nrand must be positive".into()));
    }
    let c = super::average_clustering(snapshot, false, true)?;
    let mut cl = c;
    let mut lr = 0.0;
    let mut seeds = Rng::new(seed);
    for _ in 0..nrand {
        let r = random_reference(snapshot, niter.saturating_mul(2), true, seeds.next_u64())?;
        lr += super::average_shortest_path_length(&r, false)?;
        let lattice = lattice_reference(snapshot, niter, true, seeds.next_u64())?;
        cl = cl.max(super::average_clustering(&lattice, false, true)?);
    }
    if cl == 0.0 {
        return Err(Error::InvalidArgument(
            "omega is undefined: neither the graph nor its lattice references have clustering"
                .into(),
        ));
    }
    let l = super::average_shortest_path_length(snapshot, false)?;
    Ok(lr / nrand as f64 / l - c / cl)
}

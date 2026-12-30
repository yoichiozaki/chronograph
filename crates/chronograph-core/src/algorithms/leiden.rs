//! Leiden community detection (Traag, Waltman and van Eck, 2019): fast local moving, refinement
//! of every community into well-connected subcommunities, and aggregation by the refined
//! partition, repeated until no node moves. Optimizes modularity or the Constant Potts Model
//! (CPM); seeded and deterministic. Every returned community induces a connected subgraph.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use super::community::{MoveBudget, Patience};
use super::portable::exp;
use super::rng::Rng;
use super::{check_positive, require_undirected, to_groups};
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// One level of the algorithm: a weighted graph without self-loops and node sizes (degrees for
/// modularity, node counts for CPM).
struct Level {
    adj: Vec<Vec<(usize, f64)>>,
    size: Vec<f64>,
}

impl Level {
    fn n(&self) -> usize {
        self.size.len()
    }
}

/// Moves nodes to the neighboring (or an empty) community of largest quality gain while some
/// move helps, visiting nodes from a queue that starts in a random order and receives the
/// neighbors of every moved node (Leiden's fast local moving). Ends as well when `budget` is spent.
fn move_nodes(
    level: &Level,
    comm: &mut [usize],
    gamma: f64,
    rng: &mut Rng,
    budget: &mut MoveBudget,
) {
    let k = level.n();
    let mut csize = vec![0.0f64; k];
    let mut count = vec![0usize; k];
    for v in 0..k {
        csize[comm[v]] += level.size[v];
        count[comm[v]] += 1;
    }
    let mut empty: Vec<usize> = (0..k).filter(|&c| count[c] == 0).collect();
    let mut order: Vec<usize> = (0..k).collect();
    rng.shuffle(&mut order);
    let mut queue: VecDeque<usize> = order.into_iter().collect();
    let mut queued = vec![true; k];
    let mut to = vec![0.0f64; k];
    let mut mark = vec![false; k];
    let mut touched: Vec<usize> = Vec::new();
    let mut patience = Patience::new();
    let mut looked = 0;
    let ticker = Ticker::new();
    while let Some(v) = queue.pop_front() {
        ticker.tick_by(1 + level.adj[v].len() / 32);
        queued[v] = false;
        if looked == k {
            looked = 0;
            if !patience.lasts(|| moves_quality(level, comm, gamma)) {
                break;
            }
        }
        looked += 1;
        let a = comm[v];
        csize[a] -= level.size[v];
        count[a] -= 1;
        for &(u, w) in &level.adj[v] {
            let c = comm[u];
            if !mark[c] {
                mark[c] = true;
                touched.push(c);
            }
            to[c] += w;
        }
        let gain = |c: usize, to: &[f64]| to[c] - gamma * level.size[v] * csize[c];
        let mut best = (gain(a, &to), a);
        for &c in &touched {
            let x = gain(c, &to);
            if x > best.0 {
                best = (x, c);
            }
        }
        if best.0 < 0.0 {
            // An empty community (gain 0) beats every option.
            best.1 = if count[a] == 0 {
                a
            } else {
                empty.pop().expect("an empty community exists")
            };
        }
        for &c in &touched {
            to[c] = 0.0;
            mark[c] = false;
        }
        touched.clear();
        let b = best.1;
        csize[b] += level.size[v];
        count[b] += 1;
        if b != a {
            if !budget.take() {
                break;
            }
            comm[v] = b;
            if count[a] == 0 {
                empty.push(a);
            }
            for &(u, _) in &level.adj[v] {
                if comm[u] != b && !queued[u] {
                    queued[u] = true;
                    queue.push_back(u);
                }
            }
        }
    }
}

/// What the gains of [`move_nodes`] add up to: the edges inside of the communities, each twice, less those
/// that are expected there.
fn moves_quality(level: &Level, comm: &[usize], gamma: f64) -> f64 {
    let ticker = Ticker::new();
    let mut csize = vec![0.0f64; level.n()];
    let mut inside = 0.0;
    for (v, &c) in comm.iter().enumerate() {
        ticker.tick_by(1 + level.adj[v].len() / 32);
        csize[c] += level.size[v];
        let same = level.adj[v].iter().filter(|&&(u, _)| comm[u] == c);
        inside += same.map(|&(_, w)| w).sum::<f64>();
    }
    inside - gamma * csize.iter().map(|size| size * size).sum::<f64>()
}

/// Refines every community into subcommunities: nodes start alone, and each well-connected
/// node still alone joins a well-connected subcommunity of its community (or stays) with
/// probability proportional to `exp(gain / theta)` among the moves of nonnegative gain.
fn refine(level: &Level, comm: &[usize], gamma: f64, theta: f64, rng: &mut Rng) -> Vec<usize> {
    let k = level.n();
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); k];
    for v in 0..k {
        members[comm[v]].push(v);
    }
    let mut r: Vec<usize> = (0..k).collect();
    let mut rsize = level.size.clone();
    let mut rcount = vec![1usize; k];
    // ext[v]: weight from v (later: from its subcommunity) to the rest of its community.
    let mut ext: Vec<f64> = (0..k)
        .map(|v| {
            level.adj[v]
                .iter()
                .filter(|&&(u, _)| comm[u] == comm[v])
                .map(|&(_, w)| w)
                .sum()
        })
        .collect();
    let mut to = vec![0.0f64; k];
    let mut mark = vec![false; k];
    let mut touched: Vec<usize> = Vec::new();
    let ticker = Ticker::new();
    for c in 0..k {
        let s = &members[c];
        if s.len() < 2 {
            continue;
        }
        let total: f64 = s.iter().map(|&v| level.size[v]).sum();
        let mut ready: Vec<usize> = s
            .iter()
            .copied()
            .filter(|&v| ext[v] >= gamma * level.size[v] * (total - level.size[v]))
            .collect();
        rng.shuffle(&mut ready);
        for v in ready {
            if rcount[r[v]] != 1 {
                continue;
            }
            ticker.tick_by(1 + level.adj[v].len() / 16);
            for &(u, w) in &level.adj[v] {
                if comm[u] == c {
                    let t = r[u];
                    if !mark[t] {
                        mark[t] = true;
                        touched.push(t);
                    }
                    to[t] += w;
                }
            }
            // Candidates: v's own singleton (gain 0) and the well-connected subcommunities with
            // a nonnegative gain.
            let mut options: Vec<(usize, f64)> = vec![(r[v], 0.0)];
            for &t in &touched {
                if t == r[v] {
                    continue;
                }
                let connected = ext[t] >= gamma * rsize[t] * (total - rsize[t]);
                let gain = to[t] - gamma * level.size[v] * rsize[t];
                if connected && gain >= 0.0 {
                    options.push((t, gain));
                }
            }
            let top = options.iter().map(|&(_, x)| x).fold(f64::MIN, f64::max);
            let weights: Vec<f64> = options
                .iter()
                .map(|&(_, x)| exp((x - top) / theta))
                .collect();
            let mut pick = rng.unit() * weights.iter().sum::<f64>();
            let mut chosen = options[options.len() - 1].0;
            for (&(t, _), &w) in options.iter().zip(&weights) {
                if pick < w {
                    chosen = t;
                    break;
                }
                pick -= w;
            }
            if chosen != r[v] {
                let old = r[v];
                ext[chosen] = ext[chosen] + ext[old] - 2.0 * to[chosen];
                rsize[chosen] += level.size[v];
                rcount[chosen] += 1;
                rcount[old] = 0;
                r[v] = chosen;
            }
            for &t in &touched {
                to[t] = 0.0;
                mark[t] = false;
            }
            touched.clear();
        }
    }
    r
}

/// Every community of `comm` split into its connected parts within `level`, each labeled by
/// its first node, and the number of parts.
fn connected_parts(level: &Level, comm: &[usize]) -> (Vec<usize>, usize) {
    let k = level.n();
    let mut part = vec![usize::MAX; k];
    let mut count = 0;
    let mut stack = Vec::new();
    let ticker = Ticker::new();
    for s in 0..k {
        if part[s] != usize::MAX {
            continue;
        }
        count += 1;
        part[s] = s;
        stack.push(s);
        while let Some(v) = stack.pop() {
            ticker.tick_by(1 + level.adj[v].len() / 32);
            for &(u, _) in &level.adj[v] {
                if comm[u] == comm[s] && part[u] == usize::MAX {
                    part[u] = s;
                    stack.push(u);
                }
            }
        }
    }
    (part, count)
}

/// The level whose nodes are the groups of `group` (any labels), with summed edge weights and
/// sizes; returns it and each old node's new index.
fn aggregate(level: &Level, group: &[usize]) -> (Level, Vec<usize>) {
    let mut index: HashMap<usize, usize> = HashMap::new();
    let mut new_of = vec![0usize; level.n()];
    for v in 0..level.n() {
        let next = index.len();
        new_of[v] = *index.entry(group[v]).or_insert(next);
    }
    let m = index.len();
    let mut size = vec![0.0; m];
    let mut weights: Vec<HashMap<usize, f64>> = vec![HashMap::new(); m];
    let ticker = Ticker::new();
    for v in 0..level.n() {
        size[new_of[v]] += level.size[v];
        ticker.tick_by(1 + level.adj[v].len());
        for &(u, w) in &level.adj[v] {
            let (a, b) = (new_of[v], new_of[u]);
            if a != b {
                *weights[a].entry(b).or_insert(0.0) += w;
            }
        }
    }
    let adj = weights
        .into_iter()
        .map(|map| {
            let mut list: Vec<(usize, f64)> = map.into_iter().collect();
            list.sort_unstable_by_key(|&(u, _)| u);
            list
        })
        .collect();
    (Level { adj, size }, new_of)
}

/// Leiden communities of an undirected graph, optimizing `quality` (`"cpm"`, the Constant
/// Potts Model `sum over communities of (internal weight - resolution * n_c^2 / 2)` with node
/// counts, as NetworkX's default, or `"modularity"`) with the given `resolution` and
/// refinement randomness `theta`, for at most `max_level` aggregation levels (all by default).
/// Edge weights count when `weighted`; self-loops only add to degrees. Seeded.
pub fn leiden_communities(
    snapshot: &Snapshot,
    resolution: f64,
    quality: &str,
    theta: f64,
    max_level: Option<usize>,
    seed: u64,
    weighted: bool,
) -> Result<Vec<Vec<Arc<str>>>> {
    leiden_communities_with_max_moves(
        snapshot, resolution, quality, theta, max_level, seed, weighted, None,
    )
}

/// Like [`leiden_communities`], but returns [`Error::NoConvergence`] if more than
/// `max_moves` local changes of community are needed across all levels (`None`: unlimited).
/// Refinement does not count. [`leiden_communities_so_far`] returns what it has then.
#[allow(clippy::too_many_arguments)]
pub fn leiden_communities_with_max_moves(
    snapshot: &Snapshot,
    resolution: f64,
    quality: &str,
    theta: f64,
    max_level: Option<usize>,
    seed: u64,
    weighted: bool,
    max_moves: Option<u32>,
) -> Result<Vec<Vec<Arc<str>>>> {
    let found = leiden_communities_so_far(
        snapshot, resolution, quality, theta, max_level, seed, weighted, max_moves,
    )?;
    MoveBudget::only_ended(found, max_moves)
}

/// The communities of [`leiden_communities`] after at most `max_moves` local changes of community across
/// all levels (`None`: unlimited; refinement does not count), and whether the search has ended: `false`
/// if it needs more moves. Every one is connected in either case.
#[allow(clippy::too_many_arguments)]
pub fn leiden_communities_so_far(
    snapshot: &Snapshot,
    resolution: f64,
    quality: &str,
    theta: f64,
    max_level: Option<usize>,
    seed: u64,
    weighted: bool,
    max_moves: Option<u32>,
) -> Result<(Vec<Vec<Arc<str>>>, bool)> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    check_positive("theta", theta)?;
    if !(resolution >= 0.0 && resolution.is_finite()) {
        return Err(Error::InvalidArgument(format!(
            "resolution must be nonnegative and finite, got {resolution}"
        )));
    }
    let modularity = match quality {
        "modularity" => true,
        "cpm" => false,
        other => {
            return Err(Error::InvalidArgument(format!(
                "unknown quality {other:?} (expected \"cpm\" or \"modularity\")"
            )));
        }
    };
    if max_level == Some(0) {
        return Err(Error::InvalidArgument("max_level must be positive".into()));
    }
    let n = g.n();
    let w = |x: u64| if weighted { x as f64 } else { 1.0 };
    let adj: Vec<Vec<(usize, f64)>> = (0..n)
        .map(|v| {
            g.out(v)
                .iter()
                .zip(g.out_w(v))
                .filter(|&(&u, _)| u as usize != v)
                .map(|(&u, &x)| (u as usize, w(x)))
                .collect()
        })
        .collect();
    let size: Vec<f64> = if modularity {
        (0..n)
            .map(|v| {
                g.out(v)
                    .iter()
                    .zip(g.out_w(v))
                    .map(|(&u, &x)| if u as usize == v { 2.0 * w(x) } else { w(x) })
                    .sum()
            })
            .collect()
    } else {
        vec![1.0; n]
    };
    let total: f64 = size.iter().sum();
    if g.edges == 0 || (modularity && total == 0.0) {
        let groups = to_groups(&g, (0..n).map(|v| vec![v]).collect());
        return Ok((groups, true));
    }
    let gamma = if modularity {
        resolution / total
    } else {
        resolution
    };
    let mut level = Level { adj, size };
    let mut comm: Vec<usize> = (0..n).collect();
    let mut assign: Vec<usize> = (0..n).collect();
    let mut rng = Rng::new(seed);
    let mut levels = 0;
    let mut budget = MoveBudget::new(max_moves);
    loop {
        move_nodes(&level, &mut comm, gamma, &mut rng, &mut budget);
        if budget.spent {
            break;
        }
        let distinct = {
            let mut seen = vec![false; level.n()];
            comm.iter()
                .filter(|&&c| !std::mem::replace(&mut seen[c], true))
                .count()
        };
        levels += 1;
        if distinct == level.n() || max_level.is_some_and(|m| levels >= m) {
            break;
        }
        let refined = refine(&level, &comm, gamma, theta, &mut rng);
        let refined_distinct = {
            let mut seen = vec![false; level.n()];
            refined
                .iter()
                .filter(|&&c| !std::mem::replace(&mut seen[c], true))
                .count()
        };
        // Aggregate by the refined partition. If refinement merged nothing, aggregate the
        // connected parts of the communities instead (never a disconnected community, which
        // would become one indivisible node); stop when those are single nodes too, as nothing
        // can shrink the graph any more.
        let group = if refined_distinct < level.n() {
            refined
        } else {
            let (parts, count) = connected_parts(&level, &comm);
            if count == level.n() {
                break;
            }
            parts
        };
        let (next, new_of) = aggregate(&level, &group);
        // Community labels compacted to 0..next.n() (there are at most that many).
        let mut label: HashMap<usize, usize> = HashMap::new();
        let mut next_comm = vec![usize::MAX; next.n()];
        for v in 0..level.n() {
            let fresh = label.len();
            next_comm[new_of[v]] = *label.entry(comm[v]).or_insert(fresh);
        }
        for a in assign.iter_mut() {
            *a = new_of[*a];
        }
        level = next;
        comm = next_comm;
    }
    // Split every community into its connected parts in the graph: a level-limited exit, or a
    // community that lost its bridging node in the last local moves, can leave a community
    // disconnected, and in modularity and CPM alike a community without edges between two of
    // its parts never scores higher than the parts.
    let label: Vec<usize> = (0..n).map(|v| comm[assign[v]]).collect();
    let mut seen = vec![false; n];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut stack = Vec::new();
    for s in 0..n {
        if seen[s] {
            continue;
        }
        seen[s] = true;
        let mut members = vec![s];
        stack.push(s);
        while let Some(v) = stack.pop() {
            for &u in g.out(v) {
                let u = u as usize;
                if label[u] == label[s] && !seen[u] {
                    seen[u] = true;
                    members.push(u);
                    stack.push(u);
                }
            }
        }
        groups.push(members);
    }
    Ok((to_groups(&g, groups), !budget.spent))
}

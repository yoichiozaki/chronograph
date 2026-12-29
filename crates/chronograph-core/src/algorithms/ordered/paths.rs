//! Shortest paths by the cost of their edges.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};

use super::{Cost, NO_NODE, Neighbors, Predecessors, Total, read};
use crate::cancel::Ticker;
use crate::error::{Error, Result};

#[derive(Clone, Debug)]
struct Entry<S, T> {
    cost: S,
    added: u64,
    what: T,
}

impl<S: PartialOrd, T> PartialEq for Entry<S, T> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl<S: PartialOrd, T> Eq for Entry<S, T> {}

impl<S: PartialOrd, T> PartialOrd for Entry<S, T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<S: PartialOrd, T> Ord for Entry<S, T> {
    /// The greatest entry of a `BinaryHeap` comes first.
    fn cmp(&self, other: &Self) -> Ordering {
        let cost = other.cost.partial_cmp(&self.cost);
        cost.unwrap_or(Ordering::Equal)
            .then_with(|| other.added.cmp(&self.added))
    }
}

/// The entry with the lowest cost comes first, and among equal ones the one that was added first.
#[derive(Clone, Debug)]
pub(super) struct Queue<S, T> {
    heap: BinaryHeap<Entry<S, T>>,
    added: u64,
}

impl<S: PartialOrd, T> Queue<S, T> {
    pub(super) fn new() -> Self {
        Queue {
            heap: BinaryHeap::new(),
            added: 0,
        }
    }

    pub(super) fn push(&mut self, cost: S, what: T) {
        let added = self.added;
        self.added += 1;
        self.heap.push(Entry { cost, added, what });
    }

    pub(super) fn pop(&mut self) -> Option<(S, T)> {
        self.heap.pop().map(|e| (e.cost, e.what))
    }
}

/// What a search with [`dijkstra`] has found.
#[derive(Clone, Debug, PartialEq)]
pub struct Distances<S> {
    /// The nodes whose distance is known, in the order in which it became known, nearest first.
    pub nodes: Vec<u32>,
    /// Their distances, parallel to `nodes`.
    pub distances: Vec<S>,
    /// For every node of the graph the one before it on its path, [`NO_NODE`] for sources and for nodes
    /// that were not reached.
    pub previous: Vec<u32>,
}

impl<S: Copy> Distances<S> {
    /// The distance of `v`, if it is known. `O(n)`.
    pub fn distance(&self, v: usize) -> Option<S> {
        let place = self.nodes.iter().position(|&u| u as usize == v)?;
        Some(self.distances[place])
    }

    /// The path from a source to `v`, if its distance is known. `O(n)`.
    pub fn path(&self, v: usize) -> Option<Vec<u32>> {
        self.distance(v)?;
        Some(walk_back(&self.previous, v as u32))
    }
}

/// The path that ends at `v`, along the nodes that `previous` names.
fn walk_back(previous: &[u32], v: u32) -> Vec<u32> {
    let next = |&u: &u32| Some(previous[u as usize]).filter(|&p| p != NO_NODE);
    let mut path: Vec<u32> = std::iter::successors(Some(v), next).collect();
    path.reverse();
    path
}

fn contradiction() -> Error {
    Error::InvalidArgument("contradictory paths found: negative costs?".into())
}

/// Shortest paths from the nearest of `sources` by Dijkstra's method: to all nodes with a distance of at
/// most `cutoff`, or until that of `target` is known. Among equal distances the one that was found first
/// counts, for the order of the nodes and for the paths. Costs should not be negative: `InvalidArgument` if
/// a shorter path turns up for a node whose distance is known already. `O((n + m) log n)`.
pub fn dijkstra<C: Cost>(
    g: Neighbors<'_>,
    costs: &[C],
    sources: &[u32],
    cutoff: Option<C::Sum>,
    target: Option<usize>,
) -> Result<Distances<C::Sum>> {
    let previous = vec![NO_NODE; g.node_count()];
    let (nodes, distances, previous) = settle(g, costs, sources, cutoff, target, previous)?;
    Ok(Distances {
        nodes,
        distances,
        previous,
    })
}

/// The predecessors of nodes, and the nodes with their distances, nearest first.
pub type AllShortest<S> = (Predecessors, Vec<(u32, S)>);

/// For every node that [`dijkstra`] reaches from `source` all of its predecessors on shortest paths, with
/// the distances. `O((n + m) log n)`.
pub fn dijkstra_all_predecessors<C: Cost>(
    g: Neighbors<'_>,
    costs: &[C],
    source: usize,
    cutoff: Option<C::Sum>,
) -> Result<AllShortest<C::Sum>> {
    let every = Every {
        nodes: vec![source as u32],
        lists: vec![Vec::new(); g.node_count()],
    };
    let (nodes, distances, every) = settle(g, costs, &[source as u32], cutoff, None, every)?;
    let mut reached = vec![false; g.node_count()];
    for &v in &every.nodes {
        reached[v as usize] = true;
    }
    let predecessors = Predecessors {
        nodes: every.nodes,
        lists: every.lists,
        reached,
    };
    Ok((predecessors, nodes.into_iter().zip(distances).collect()))
}

/// What a search remembers of the ways to a node.
trait Ways {
    /// `v` leads to `w` by a shorter way than any before.
    fn shorter(&mut self, v: u32, w: u32, first: bool);
    /// `v` leads to `w` by a way as short as the shortest one.
    fn equal(&mut self, v: u32, w: u32);
}

/// The first shortest one.
impl Ways for Vec<u32> {
    fn shorter(&mut self, v: u32, w: u32, _: bool) {
        self[w as usize] = v;
    }

    fn equal(&mut self, _: u32, _: u32) {}
}

/// All shortest ones, and the nodes in the order in which they were found.
struct Every {
    nodes: Vec<u32>,
    lists: Vec<Vec<u32>>,
}

impl Ways for Every {
    fn shorter(&mut self, v: u32, w: u32, first: bool) {
        if first {
            self.nodes.push(w);
        }
        let list = &mut self.lists[w as usize];
        list.clear();
        list.push(v);
    }

    fn equal(&mut self, v: u32, w: u32) {
        self.lists[w as usize].push(v);
    }
}

type Settled<S, W> = (Vec<u32>, Vec<S>, W);

// What a search knows of a node: nothing, a way there, or its distance. (Memory full of zeros costs
// nothing until it is used, which matters to a search that ends soon.)
const NEW: u8 = 0;
const SEEN: u8 = 1;
const KNOWN: u8 = 2;

fn settle<C: Cost, W: Ways>(
    g: Neighbors<'_>,
    costs: &[C],
    sources: &[u32],
    cutoff: Option<C::Sum>,
    target: Option<usize>,
    mut ways: W,
) -> Result<Settled<C::Sum, W>> {
    g.check(sources.iter().map(|&s| s as usize).chain(target))?;
    g.check_costs(costs)?;
    let ticker = Ticker::new();
    let zero = C::Sum::default();
    let mut state = vec![NEW; g.node_count()];
    let mut best = vec![zero; g.node_count()];
    let mut queue = Queue::new();
    for &s in sources {
        state[s as usize] = SEEN;
        queue.push(zero, s);
    }
    let (mut nodes, mut distances) = (Vec::new(), Vec::new());
    while let Some((distance, v)) = queue.pop() {
        if state[v as usize] == KNOWN {
            continue;
        }
        state[v as usize] = KNOWN;
        best[v as usize] = distance;
        nodes.push(v);
        distances.push(distance);
        if target == Some(v as usize) {
            break;
        }
        let entries = g.entries(v as usize);
        read(&ticker, entries.len());
        for (&w, &cost) in g.of(v as usize).iter().zip(&costs[entries]) {
            let there = cost.after(distance);
            if cutoff.is_some_and(|cutoff| there > cutoff) {
                continue;
            }
            let known = best[w as usize];
            match state[w as usize] {
                KNOWN if there < known => return Err(contradiction()),
                SEEN | KNOWN if there == known => ways.equal(v, w),
                KNOWN => {}
                SEEN if there >= known => {}
                before => {
                    ways.shorter(v, w, before == NEW);
                    state[w as usize] = SEEN;
                    best[w as usize] = there;
                    queue.push(there, w);
                }
            }
        }
    }
    Ok((nodes, distances, ways))
}

/// A shortest path from `source` to `target` with its cost, or `None`: by Dijkstra's method from both
/// ends in turn. `out` and `inc` are the outgoing and the incoming lists, each with its costs, about which
/// [`dijkstra`] says more. `O((n + m) log n)`, and far less for nodes that are near.
pub fn bidirectional_dijkstra<C: Cost>(
    out: (Neighbors<'_>, &[C]),
    inc: (Neighbors<'_>, &[C]),
    source: usize,
    target: usize,
) -> Result<Option<(C::Sum, Vec<u32>)>> {
    for (g, costs) in [out, inc] {
        g.check([source, target])?;
        g.check_costs(costs)?;
    }
    let ends = (source as u32, target as u32);
    meet_dijkstra([out, inc], ends, |_| true, |_, _| true, Kept::Node)
}

/// What a search from both ends keeps of the best path so far. It can find a shorter way to the node on it where
/// both sides met, and yet the whole path costs as much as before, because a float has rounded the difference
/// away. NetworkX has a search of either kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kept {
    /// The node: the path takes the ways that are known at the end.
    Node,
    /// The path as it was when it was found.
    Path,
}

/// [`bidirectional_dijkstra`] in the part of the graph with the nodes and the edges for which `node` and
/// `edge` are true (an edge as the pair of its ends in its direction).
pub(super) fn meet_dijkstra<C: Cost>(
    sides: [(Neighbors<'_>, &[C]); 2],
    (source, target): (u32, u32),
    node: impl Fn(u32) -> bool,
    edge: impl Fn(u32, u32) -> bool,
    kept: Kept,
) -> Result<Option<(C::Sum, Vec<u32>)>> {
    struct Side<S> {
        state: Vec<u8>,
        best: Vec<S>,
        next: Vec<u32>,
        queue: Queue<S, u32>,
    }
    let zero = C::Sum::default();
    if source == target {
        return Ok(Some((zero, vec![source])));
    }
    let ticker = Ticker::new();
    let n = sides[0].0.node_count();
    let mut own = [source, target].map(|end| {
        let mut side = Side {
            state: vec![NEW; n],
            best: vec![zero; n],
            next: vec![NO_NODE; n],
            queue: Queue::new(),
        };
        side.state[end as usize] = SEEN;
        side.queue.push(zero, end);
        side
    });
    // The cost of the best path so far, a node on it that both sides have seen, and its neighbors there. The ways
    // from these on do not change any more.
    let mut best: Option<(C::Sum, u32, [u32; 2])> = None;
    let mut turn = 1;
    while !own[0].queue.heap.is_empty() && !own[1].queue.heap.is_empty() {
        turn = 1 - turn;
        let [first, second] = &mut own;
        let (here, there) = if turn == 0 {
            (first, second)
        } else {
            (second, first)
        };
        let Some((distance, v)) = here.queue.pop() else {
            break;
        };
        if here.state[v as usize] == KNOWN {
            continue;
        }
        here.state[v as usize] = KNOWN;
        here.best[v as usize] = distance;
        if there.state[v as usize] == KNOWN {
            return Ok(best.map(|(cost, meeting, then)| {
                let now = [0, 1].map(|side| own[side].next[meeting as usize]);
                let beside = if kept == Kept::Node { now } else { then };
                let [mut path, rest] = [0, 1].map(|side| match beside[side] {
                    NO_NODE => Vec::new(),
                    next => walk_back(&own[side].next, next),
                });
                path.push(meeting);
                path.extend(rest.into_iter().rev());
                (cost, path)
            }));
        }
        let (g, costs) = sides[turn];
        let entries = g.entries(v as usize);
        read(&ticker, entries.len());
        for (&w, &cost) in g.of(v as usize).iter().zip(&costs[entries]) {
            let allowed = if turn == 0 { edge(v, w) } else { edge(w, v) };
            if !allowed || !node(w) {
                continue;
            }
            let way = cost.after(distance);
            let known = here.best[w as usize];
            match here.state[w as usize] {
                KNOWN if way < known => return Err(contradiction()),
                KNOWN => continue,
                SEEN if way >= known => continue,
                _ => {}
            }
            here.state[w as usize] = SEEN;
            here.best[w as usize] = way;
            here.next[w as usize] = v;
            here.queue.push(way, w);
            if there.state[w as usize] != NEW {
                let whole = C::join(way, there.best[w as usize]);
                if best.is_none_or(|(cost, ..)| cost > whole) {
                    let other = there.next[w as usize];
                    best = Some((whole, w, if turn == 0 { [v, other] } else { [other, v] }));
                }
            }
        }
    }
    Ok(None)
}

/// What [`bellman_ford`] has found.
#[derive(Clone, Debug, PartialEq)]
pub struct Relaxed<S> {
    /// The nodes that were reached, with all of their predecessors on shortest paths.
    pub predecessors: Predecessors,
    /// The distances, parallel to [`Predecessors::nodes`].
    pub distances: Vec<S>,
    /// If a source leads to a cycle of negative cost, a node on it or behind it. Then the rest is what the
    /// search knew when it found that out, and no distance means anything.
    pub negative_cycle: Option<u32>,
}

/// Shortest paths from the nearest of `sources`, whatever the sign of the costs, by the method of Bellman,
/// Ford and Moore with a queue. With `early`, it also looks for signs of a negative cycle before a node
/// has been in the queue as many times as there are nodes. `O(n m)`.
pub fn bellman_ford<C: Cost>(
    g: Neighbors<'_>,
    costs: &[C],
    sources: &[u32],
    early: bool,
) -> Result<Relaxed<C::Sum>> {
    g.check(sources.iter().map(|&s| s as usize))?;
    g.check_costs(costs)?;
    const NO_EDGE: (u32, u32) = (NO_NODE, NO_NODE);
    let ticker = Ticker::new();
    let n = g.node_count();
    let mut best = vec![C::Sum::default(); n];
    let mut reached = vec![false; n];
    let mut lists: Vec<Vec<u32>> = vec![Vec::new(); n];
    let mut nodes = sources.to_vec();
    let mut waiting = vec![false; n];
    let mut rounds = vec![0u32; n];
    // The edge that improved a node last, and the one with which the improvements before it began.
    let mut last = vec![NO_NODE; n];
    let mut origin = vec![NO_EDGE; n];
    for &s in sources {
        reached[s as usize] = true;
        waiting[s as usize] = true;
    }
    let mut queue = VecDeque::from(sources.to_vec());
    let mut negative_cycle = None;
    'search: while let Some(u) = queue.pop_front() {
        waiting[u as usize] = false;
        // A predecessor that is still to come will improve this node once more.
        if lists[u as usize].iter().any(|&p| waiting[p as usize]) {
            ticker.tick();
            continue;
        }
        let distance = best[u as usize];
        let entries = g.entries(u as usize);
        read(&ticker, entries.len());
        for (&v, &cost) in g.of(u as usize).iter().zip(&costs[entries]) {
            let there = cost.after(distance);
            let place = v as usize;
            let shorter = if reached[place] {
                there < best[place]
            } else {
                there.into() < Total::Float(f64::INFINITY)
            };
            if shorter {
                if early {
                    let (a, b) = origin[u as usize];
                    if v == a || v == b {
                        lists[place].push(u);
                        negative_cycle = Some(v);
                        break 'search;
                    }
                    origin[place] = if last[place] == u {
                        origin[u as usize]
                    } else {
                        (u, v)
                    };
                }
                if !waiting[place] {
                    queue.push_back(v);
                    waiting[place] = true;
                    rounds[place] += 1;
                    if rounds[place] as usize == n {
                        negative_cycle = Some(v);
                        break 'search;
                    }
                }
                if !std::mem::replace(&mut reached[place], true) {
                    nodes.push(v);
                }
                best[place] = there;
                lists[place].clear();
                lists[place].push(u);
                last[place] = u;
            } else if reached[place] && there == best[place] {
                lists[place].push(u);
            }
        }
    }
    Ok(Relaxed {
        distances: nodes.iter().map(|&v| best[v as usize]).collect(),
        predecessors: Predecessors {
            nodes,
            lists,
            reached,
        },
        negative_cycle,
    })
}

/// Costs that are not negative, for paths that are the same as with `costs`: the cost of each edge from `u` to `v`,
/// plus `distances[u]`, minus `distances[v]`, where these are the distances of all nodes that
/// [`bellman_ford`] finds from all of them at once (the method of Johnson). Floats round, in this order.
/// `InvalidArgument` unless there is a distance for every node. `O(n + m)`.
pub fn reweigh<C: Cost>(g: Neighbors<'_>, costs: &[C], distances: &[C::Sum]) -> Result<Vec<Total>> {
    g.check_costs(costs)?;
    if distances.len() != g.node_count() {
        return Err(Error::InvalidArgument(format!(
            "{} distances for {} nodes",
            distances.len(),
            g.node_count()
        )));
    }
    let ticker = Ticker::new();
    let mut out = Vec::with_capacity(costs.len());
    for u in 0..g.node_count() {
        let entries = g.entries(u);
        read(&ticker, entries.len());
        let entries = g.of(u).iter().zip(&costs[entries]);
        out.extend(entries.map(|(&v, cost)| {
            let from: Total = cost.after(distances[u]).into();
            from + -distances[v as usize].into()
        }));
    }
    Ok(out)
}

/// A shortest path from `source` to `target`, or `None`, by the A* method. `estimate(v)` says how far it
/// still is from `v`: it is asked once for every node that is seen, and should never say more than it is. A
/// way that is estimated to be longer than `cutoff` is given up. `InvalidArgument` for a negative cost on
/// the way. `O((n + m) log n)` if the estimates fall along every edge by at most its cost.
pub fn astar<C: Cost, E: From<Error>>(
    g: Neighbors<'_>,
    costs: &[C],
    (source, target): (usize, usize),
    cutoff: Option<Total>,
    mut estimate: impl FnMut(usize) -> std::result::Result<Total, E>,
) -> std::result::Result<Option<Vec<u32>>, E> {
    g.check([source, target])?;
    g.check_costs(costs)?;
    let ticker = Ticker::new();
    let n = g.node_count();
    // For every node the cost of the best way so far and the estimate from there on.
    let mut known: Vec<Option<(C::Sum, Total)>> = vec![None; n];
    // For every node whose list has been read the one before it; the source has itself.
    let mut before = vec![NO_NODE; n];
    let (source, target) = (source as u32, target as u32);
    let mut queue = Queue::new();
    queue.push(Total::default(), (source, C::Sum::default(), source));
    while let Some((_, (v, distance, parent))) = queue.pop() {
        if v == target {
            let mut path = vec![v];
            let mut at = parent;
            while path.last() != Some(&source) {
                path.push(at);
                at = before[at as usize];
            }
            path.reverse();
            return Ok(Some(path));
        }
        if before[v as usize] == v {
            continue;
        }
        if before[v as usize] != NO_NODE
            && known[v as usize].is_some_and(|(best, _)| best < distance)
        {
            continue;
        }
        before[v as usize] = parent;
        let entries = g.entries(v as usize);
        read(&ticker, entries.len());
        for (&w, &cost) in g.of(v as usize).iter().zip(&costs[entries]) {
            let there = cost.after(distance);
            if there < distance {
                return Err(contradiction().into());
            }
            let rest = match known[w as usize] {
                Some((best, _)) if best <= there => continue,
                Some((_, rest)) => rest,
                None => estimate(w as usize)?,
            };
            let whole = there.into() + rest;
            if cutoff.is_some_and(|cutoff| whole > cutoff) {
                continue;
            }
            known[w as usize] = Some((there, rest));
            queue.push(whole, (w, there, v));
        }
    }
    Ok(None)
}

/// All shortest paths to a node, one at a time: every way back from it along its predecessors to a
/// source that does not visit a node twice.
#[derive(Clone, Debug)]
pub struct ShortestPaths {
    predecessors: std::sync::Arc<Predecessors>,
    source: Vec<bool>,
    /// The nodes from the target back, each with its next predecessor's place in its list.
    path: Vec<(u32, usize)>,
    on_path: Vec<bool>,
    /// Whether the last of them can still be a source that nobody has been told of.
    fresh: bool,
}

impl ShortestPaths {
    /// The paths from `sources` to `target`; `None` if it was not reached.
    pub fn new(
        predecessors: std::sync::Arc<Predecessors>,
        sources: &[u32],
        target: usize,
    ) -> Option<ShortestPaths> {
        if !*predecessors.reached.get(target)? {
            return None;
        }
        let n = predecessors.reached.len();
        let mut source = vec![false; n];
        for &s in sources {
            *source.get_mut(s as usize)? = true;
        }
        let mut on_path = vec![false; n];
        on_path[target] = true;
        Some(ShortestPaths {
            predecessors,
            source,
            path: vec![(target as u32, 0)],
            on_path,
            fresh: true,
        })
    }
}

impl Iterator for ShortestPaths {
    type Item = Vec<u32>;

    fn next(&mut self) -> Option<Vec<u32>> {
        let ticker = Ticker::new();
        loop {
            ticker.tick();
            let &(node, _) = self.path.last()?;
            // NetworkX gives a path again when it comes back to a source that has predecessors itself.
            if std::mem::replace(&mut self.fresh, false) && self.source[node as usize] {
                return Some(self.path.iter().rev().map(|&(v, _)| v).collect());
            }
            self.fresh = true;
            let list = &self.predecessors.lists[node as usize];
            let place = self.path.last_mut().map(|(_, place)| place)?;
            let free = list[*place..]
                .iter()
                .position(|&p| !self.on_path[p as usize]);
            match free {
                Some(skipped) => {
                    let next = list[*place + skipped];
                    *place += skipped + 1;
                    self.path.push((next, 0));
                    self.on_path[next as usize] = true;
                }
                None => {
                    self.path.pop();
                    self.on_path[node as usize] = false;
                }
            }
        }
    }
}

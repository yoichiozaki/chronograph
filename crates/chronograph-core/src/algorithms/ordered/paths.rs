//! Shortest paths by the cost of their edges.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};

use super::reached::Reached;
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
    /// The place in `nodes` of the one before each on its path, [`NO_NODE`] for sources. Parallel to `nodes`, too.
    pub previous: Vec<u32>,
}

impl<S: Copy> Distances<S> {
    /// The distance of `v`, if it is known. `O(n)`.
    pub fn distance(&self, v: usize) -> Option<S> {
        self.place(v).map(|place| self.distances[place])
    }

    /// The path from a source to `v`, if its distance is known. `O(n)`.
    pub fn path(&self, v: usize) -> Option<Vec<u32>> {
        let mut path = back(self.place(v)? as u32, |place| self.previous[place]);
        path.reverse();
        Some(path.into_iter().map(|p| self.nodes[p as usize]).collect())
    }

    fn place(&self, v: usize) -> Option<usize> {
        self.nodes.iter().position(|&u| u as usize == v)
    }
}

/// `i` and what `before` leads to from there, one after the other, up to [`NO_NODE`].
fn back(i: u32, before: impl Fn(usize) -> u32) -> Vec<u32> {
    let next = |&i: &u32| Some(before(i as usize)).filter(|&i| i != NO_NODE);
    std::iter::successors(Some(i), next).collect()
}

fn contradiction() -> Error {
    Error::InvalidArgument("contradictory paths found: negative costs?".into())
}

/// Shortest paths from the nearest of `sources` by Dijkstra's method: to all nodes with a distance of at
/// most `cutoff`, or until that of `target` is known. Among equal distances the one that was found first
/// counts, for the order of the nodes and for the paths. Costs should not be negative: `InvalidArgument` if
/// a shorter path turns up for a node whose distance is known already. `O((n + m) log n)` for the nodes and edges
/// within `cutoff`.
pub fn dijkstra<C: Cost>(
    g: Neighbors<'_>,
    costs: &[C],
    sources: &[u32],
    cutoff: Option<C::Sum>,
    target: Option<usize>,
) -> Result<Distances<C::Sum>> {
    let found = settle(g, costs, sources, cutoff, target, false)?;
    let mut place = vec![NO_NODE; found.nodes.len()];
    let mut previous = Vec::with_capacity(found.known.len());
    for (k, &i) in (0..).zip(&found.known) {
        place[i as usize] = k;
        let before = found.ways[i as usize].before as usize;
        previous.push(place.get(before).copied().unwrap_or(NO_NODE));
    }
    let (nodes, distances) = found.distances().unzip();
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
    let found = settle(g, costs, &[source as u32], cutoff, None, true)?;
    let distances = found.distances().collect();
    let predecessors = Predecessors {
        nodes: found.nodes,
        sources: 1,
        lists: found.lists,
    };
    Ok((predecessors, distances))
}

/// The best way to a node that a search knows of so far.
struct Way<S> {
    length: S,
    /// The number of the node before it, [`NO_NODE`] for a source.
    before: u32,
    /// Whether there is no shorter one.
    known: bool,
}

/// What [`settle`] has found. The nodes have numbers, their places in `nodes`, in the order in which it reached them.
struct Settled<S> {
    nodes: Vec<u32>,
    ways: Vec<Way<S>>,
    /// All of the nodes that lead to each on shortest ways, if they are wanted.
    lists: Vec<Vec<u32>>,
    /// Those whose distance is known, nearest first.
    known: Vec<u32>,
}

impl<S: Copy> Settled<S> {
    fn distances(&self) -> impl Iterator<Item = (u32, S)> + '_ {
        let known = self.known.iter().map(|&i| i as usize);
        known.map(|i| (self.nodes[i], self.ways[i].length))
    }
}

fn settle<C: Cost>(
    g: Neighbors<'_>,
    costs: &[C],
    sources: &[u32],
    cutoff: Option<C::Sum>,
    target: Option<usize>,
    every: bool,
) -> Result<Settled<C::Sum>> {
    g.check(sources.iter().map(|&s| s as usize).chain(target))?;
    g.check_costs(costs)?;
    let ticker = Ticker::new();
    let mut reached = Reached::new(g.node_count());
    let (mut ways, mut lists, mut known) = (Vec::new(), Vec::new(), Vec::new());
    let mut queue = Queue::new();
    for &s in sources {
        if reached.insert(s) {
            let length = C::Sum::default();
            queue.push(length, ways.len() as u32);
            ways.push(Way {
                length,
                before: NO_NODE,
                known: false,
            });
            lists.extend(every.then(Vec::new));
        }
    }
    while let Some((distance, i)) = queue.pop() {
        let way = &mut ways[i as usize];
        if std::mem::replace(&mut way.known, true) {
            continue;
        }
        way.length = distance;
        known.push(i);
        let v = reached.nodes()[i as usize] as usize;
        if target == Some(v) {
            break;
        }
        let entries = g.entries(v);
        read(&ticker, entries.len());
        for (&w, &cost) in g.of(v).iter().zip(&costs[entries]) {
            let there = cost.after(distance);
            if cutoff.is_some_and(|cutoff| there > cutoff) {
                continue;
            }
            let new = Way {
                length: there,
                before: i,
                known: false,
            };
            let Some(j) = reached.number(w) else {
                reached.insert(w);
                queue.push(there, ways.len() as u32);
                ways.push(new);
                lists.extend(every.then(|| vec![i]));
                continue;
            };
            let way = &mut ways[j];
            if there == way.length {
                if every {
                    lists[j].push(i);
                }
            } else if there < way.length {
                if way.known {
                    return Err(contradiction());
                }
                *way = new;
                queue.push(there, j as u32);
                if every {
                    lists[j].clear();
                    lists[j].push(i);
                }
            }
        }
    }
    Ok(Settled {
        nodes: reached.into_nodes(),
        ways,
        lists,
        known,
    })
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
    /// What one of the searches knows. Nodes have the numbers of `reached`.
    struct Side<S> {
        reached: Reached,
        ways: Vec<Way<S>>,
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
            reached: Reached::new(n),
            ways: vec![Way {
                length: zero,
                before: NO_NODE,
                known: false,
            }],
            queue: Queue::new(),
        };
        side.reached.insert(end);
        side.queue.push(zero, 0);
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
        let Some((distance, i)) = here.queue.pop() else {
            break;
        };
        let way = &mut here.ways[i as usize];
        if std::mem::replace(&mut way.known, true) {
            continue;
        }
        way.length = distance;
        let v = here.reached.nodes()[i as usize];
        if there.reached.number(v).is_some_and(|j| there.ways[j].known) {
            return Ok(best.map(|(cost, meeting, then)| {
                // The nodes of a side from the one beside the meeting on, up to the end.
                let [mut path, rest] = [0, 1].map(|turn| {
                    let side = &own[turn];
                    let now = side.reached.number(meeting).map(|j| side.ways[j].before);
                    let beside = now.filter(|_| kept == Kept::Node).unwrap_or(then[turn]);
                    let numbers = match beside {
                        NO_NODE => Vec::new(),
                        beside => back(beside, |i| side.ways[i].before),
                    };
                    let nodes = numbers.iter().map(|&i| side.reached.nodes()[i as usize]);
                    nodes.collect::<Vec<u32>>()
                });
                path.reverse();
                path.push(meeting);
                path.extend(rest);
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
            let length = cost.after(distance);
            let new = Way {
                length,
                before: i,
                known: false,
            };
            let number = here.reached.number(w);
            match number.map(|j| &mut here.ways[j]) {
                None => {
                    here.reached.insert(w);
                    here.ways.push(new);
                }
                Some(way) if way.known && length < way.length => return Err(contradiction()),
                Some(way) if way.known || length >= way.length => continue,
                Some(way) => *way = new,
            }
            let j = number.unwrap_or(here.ways.len() - 1);
            here.queue.push(length, j as u32);
            if let Some(other) = there.reached.number(w).map(|j| &there.ways[j]) {
                let whole = C::join(length, other.length);
                if best.is_none_or(|(cost, ..)| cost > whole) {
                    let other = other.before;
                    best = Some((whole, w, if turn == 0 { [i, other] } else { [other, i] }));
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
    /// What the search knows of a node that it has reached.
    struct Known<S> {
        best: S,
        waiting: bool,
        rounds: usize,
        /// The number of the node that improved it last, and the edge with which the improvements before that began.
        last: u32,
        origin: (u32, u32),
    }
    let new = || Known {
        best: C::Sum::default(),
        waiting: false,
        rounds: 0,
        last: NO_NODE,
        origin: (NO_NODE, NO_NODE),
    };
    let ticker = Ticker::new();
    let mut reached = Reached::new(g.node_count());
    for &s in sources {
        reached.insert(s);
    }
    let sources = reached.nodes().len();
    let mut known: Vec<Known<C::Sum>> = std::iter::repeat_with(new).take(sources).collect();
    let mut lists: Vec<Vec<u32>> = vec![Vec::new(); sources];
    known.iter_mut().for_each(|own| own.waiting = true);
    let mut queue: VecDeque<usize> = (0..sources).collect();
    let mut negative_cycle = None;
    'search: while let Some(i) = queue.pop_front() {
        known[i].waiting = false;
        // A predecessor that is still to come will improve this node once more.
        if lists[i].iter().any(|&p| known[p as usize].waiting) {
            ticker.tick();
            continue;
        }
        let (u, distance) = (reached.nodes()[i], known[i].best);
        let entries = g.entries(u as usize);
        read(&ticker, entries.len());
        for (&v, &cost) in g.of(u as usize).iter().zip(&costs[entries]) {
            let there = cost.after(distance);
            let number = reached.number(v);
            let shorter = match number {
                Some(j) => there < known[j].best,
                None => there.into() < Total::Float(f64::INFINITY),
            };
            if shorter {
                let j = number.unwrap_or(known.len());
                if number.is_none() {
                    reached.insert(v);
                    known.push(new());
                    lists.push(Vec::new());
                }
                let origin = known[i].origin;
                let own = &mut known[j];
                if early {
                    if v == origin.0 || v == origin.1 {
                        lists[j].push(i as u32);
                        negative_cycle = Some(v);
                        break 'search;
                    }
                    own.origin = if own.last == i as u32 { origin } else { (u, v) };
                }
                if !own.waiting {
                    queue.push_back(j);
                    own.waiting = true;
                    own.rounds += 1;
                    if own.rounds == g.node_count() {
                        negative_cycle = Some(v);
                        break 'search;
                    }
                }
                own.best = there;
                own.last = i as u32;
                lists[j].clear();
                lists[j].push(i as u32);
            } else if let Some(j) = number.filter(|&j| there == known[j].best) {
                lists[j].push(i as u32);
            }
        }
    }
    Ok(Relaxed {
        distances: known.iter().map(|own| own.best).collect(),
        predecessors: Predecessors {
            nodes: reached.into_nodes(),
            sources,
            lists,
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
    let mut reached = Reached::new(g.node_count());
    reached.insert(source as u32);
    // For every node that was reached, by its number, the cost of the best way so far and the estimate from there on.
    let mut known: Vec<Option<(C::Sum, Total)>> = vec![None];
    // The number of the one before it if its list has been read; the source has itself.
    let mut before = vec![NO_NODE];
    let mut queue = Queue::new();
    queue.push(Total::default(), (0, C::Sum::default(), 0));
    while let Some((_, (i, distance, parent))) = queue.pop() {
        let own = i as usize;
        let v = reached.nodes()[own] as usize;
        if v == target {
            let next = |&i: &u32| (i != 0).then(|| before[i as usize]);
            let last = (i != 0).then_some(parent);
            let path = std::iter::once(i).chain(std::iter::successors(last, next));
            let mut path: Vec<u32> = path.map(|i| reached.nodes()[i as usize]).collect();
            path.reverse();
            return Ok(Some(path));
        }
        let worse = |(best, _): (C::Sum, Total)| best < distance;
        if before[own] == i || (before[own] != NO_NODE && known[own].is_some_and(worse)) {
            continue;
        }
        before[own] = parent;
        let entries = g.entries(v);
        read(&ticker, entries.len());
        for (&w, &cost) in g.of(v).iter().zip(&costs[entries]) {
            let there = cost.after(distance);
            if there < distance {
                return Err(contradiction().into());
            }
            if reached.insert(w) {
                known.push(None);
                before.push(NO_NODE);
            }
            let Some(j) = reached.number(w) else { continue };
            let rest = match known[j] {
                Some((best, _)) if best <= there => continue,
                Some((_, rest)) => rest,
                None => estimate(w as usize)?,
            };
            let whole = there.into() + rest;
            if cutoff.is_some_and(|cutoff| whole > cutoff) {
                continue;
            }
            known[j] = Some((there, rest));
            queue.push(whole, (j as u32, there, i));
        }
    }
    Ok(None)
}

/// All shortest paths to a node, one at a time: every way back from it along its predecessors to a
/// source that does not visit a node twice.
#[derive(Clone, Debug)]
pub struct ShortestPaths {
    predecessors: std::sync::Arc<Predecessors>,
    /// The nodes from the target back by their places, each with its next predecessor's place in its list.
    path: Vec<(u32, usize)>,
    /// Once the path is a long one, for each node that was reached whether it is on it. (For a near target, this list
    /// would take longer than the paths.)
    on_path: Vec<bool>,
    /// Whether the last of them can still be a source that nobody has been told of.
    fresh: bool,
}

/// Up to this length, the path itself says what is on it.
const SHORT: usize = 32;

impl ShortestPaths {
    /// The paths from the sources to the node with the place `target` among those that were reached.
    pub fn new(predecessors: std::sync::Arc<Predecessors>, target: usize) -> ShortestPaths {
        ShortestPaths {
            predecessors,
            path: vec![(target as u32, 0)],
            on_path: Vec::new(),
            fresh: true,
        }
    }

    fn is_free(&self, place: u32) -> bool {
        if self.on_path.is_empty() {
            self.path.iter().all(|&(on_path, _)| on_path != place)
        } else {
            !self.on_path[place as usize]
        }
    }

    fn extend(&mut self, place: u32) {
        self.path.push((place, 0));
        if !self.on_path.is_empty() {
            self.on_path[place as usize] = true;
        } else if self.path.len() > SHORT {
            self.on_path = vec![false; self.predecessors.nodes.len()];
            for &(place, _) in &self.path {
                self.on_path[place as usize] = true;
            }
        }
    }
}

impl Iterator for ShortestPaths {
    type Item = Vec<u32>;

    fn next(&mut self) -> Option<Vec<u32>> {
        let ticker = Ticker::new();
        let known = self.predecessors.clone();
        loop {
            ticker.tick();
            let &(place, tried) = self.path.last()?;
            // NetworkX gives a path again when it comes back to a source that has predecessors itself.
            if std::mem::replace(&mut self.fresh, false) && (place as usize) < known.sources {
                let path = self.path.iter().rev();
                return Some(path.map(|&(p, _)| known.nodes[p as usize]).collect());
            }
            self.fresh = true;
            let list = &known.lists[place as usize][tried..];
            let free = list.iter().position(|&p| self.is_free(p));
            if let Some(skipped) = free {
                if let Some((_, tried)) = self.path.last_mut() {
                    *tried += skipped + 1;
                }
                self.extend(list[skipped]);
            } else {
                self.path.pop();
                if let Some(on_path) = self.on_path.get_mut(place as usize) {
                    *on_path = false;
                }
            }
        }
    }
}

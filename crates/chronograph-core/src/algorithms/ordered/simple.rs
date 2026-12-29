//! Paths that visit no node twice, one at a time.

use std::collections::HashSet;

use super::paths::{Kept, Queue, meet_dijkstra};
use super::search::meet;
use super::{Cost, Neighbors};
use crate::cancel::Ticker;
use crate::error::Result;

/// All simple paths from a node to any of some others, in the order of a depth-first search. It holds no
/// lists: whoever asks for the next path passes them.
#[derive(Clone, Debug)]
pub struct SimplePaths {
    source: u32,
    is_target: Vec<bool>,
    /// The targets that are not on the path.
    open: usize,
    cutoff: usize,
    /// The entries that lead to the nodes of the path behind the source.
    path: Vec<usize>,
    on_path: Vec<bool>,
    /// For every node of the path where to go on in its list.
    next: Vec<(u32, usize)>,
    begun: bool,
}

impl SimplePaths {
    /// The simple paths from `source` to a node of `targets` with at most `cutoff` edges.
    /// `InvalidArgument` if one of them is not a node of `g`.
    pub fn new(
        g: Neighbors<'_>,
        source: usize,
        targets: &[u32],
        cutoff: Option<usize>,
    ) -> Result<SimplePaths> {
        g.check(targets.iter().map(|&t| t as usize).chain([source]))?;
        let mut is_target = vec![false; g.node_count()];
        let mut open = 0;
        for &t in targets {
            open += usize::from(!std::mem::replace(&mut is_target[t as usize], true));
        }
        Ok(SimplePaths {
            source: source as u32,
            open,
            is_target,
            cutoff: cutoff.unwrap_or(usize::MAX),
            path: Vec::new(),
            on_path: vec![false; g.node_count()],
            next: Vec::new(),
            begun: false,
        })
    }

    /// The next path as the places of its edges among the entries of the lists `g`, which must be those
    /// that [`SimplePaths::new`] got. An entry that is there twice, for parallel edges, makes two paths.
    /// The path of the source alone has no edges. Between two paths there can be a long way.
    pub fn next(&mut self, g: Neighbors<'_>) -> Option<Vec<usize>> {
        let ticker = Ticker::new();
        if !std::mem::replace(&mut self.begun, true) {
            let found = self.is_target[self.source as usize];
            self.enter(g, self.source);
            if found {
                return Some(Vec::new());
            }
        }
        while let Some(&mut (v, ref mut at)) = self.next.last_mut() {
            ticker.tick();
            let list = &g.of(v as usize)[*at..];
            let Some(skipped) = list.iter().position(|&w| !self.on_path[w as usize]) else {
                self.leave(v);
                continue;
            };
            let entry = g.entries(v as usize).start + *at + skipped;
            let w = list[skipped];
            *at += skipped + 1;
            let found = self.is_target[w as usize].then(|| {
                let mut path = self.path.clone();
                path.push(entry);
                path
            });
            self.path.push(entry);
            self.enter(g, w);
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// Puts `v` on the path and looks at its list, unless no target can come behind it.
    fn enter(&mut self, g: Neighbors<'_>, v: u32) {
        self.on_path[v as usize] = true;
        self.open -= usize::from(self.is_target[v as usize]);
        let further = self.path.len() < self.cutoff && self.open > 0;
        let at = if further { 0 } else { g.of(v as usize).len() };
        self.next.push((v, at));
    }

    /// Takes `v`, the last one, off the path.
    fn leave(&mut self, v: u32) {
        self.on_path[v as usize] = false;
        self.open += usize::from(self.is_target[v as usize]);
        self.next.pop();
        self.path.pop();
    }
}

/// The simple paths from a node to another one, the cheapest first, by the method of Yen. Like
/// [`SimplePaths`], it holds no lists. Among equal ones, the one that was found first comes first.
#[derive(Clone, Debug)]
pub struct CheapestPaths<S> {
    source: u32,
    target: u32,
    directed: bool,
    given: Vec<Vec<u32>>,
    waiting: Queue<S, Vec<u32>>,
    /// The paths in `waiting`: each is there only once.
    known: HashSet<Vec<u32>>,
    done: bool,
}

/// How [`CheapestPaths`] looks for the best path between two nodes that avoids some nodes and edges.
trait Detour<S> {
    fn find(
        &self,
        ends: (u32, u32),
        node: impl Fn(u32) -> bool,
        edge: impl Fn(u32, u32) -> bool,
    ) -> Result<Option<(S, Vec<u32>)>>;
}

struct ByHops<'a> {
    out: Neighbors<'a>,
    inc: Neighbors<'a>,
}

impl Detour<u64> for ByHops<'_> {
    fn find(
        &self,
        ends: (u32, u32),
        node: impl Fn(u32) -> bool,
        edge: impl Fn(u32, u32) -> bool,
    ) -> Result<Option<(u64, Vec<u32>)>> {
        let path = meet(self.out, self.inc, ends, node, edge);
        Ok(path.map(|path| (path.len() as u64 - 1, path)))
    }
}

struct ByCost<'a, C> {
    sides: [(Neighbors<'a>, &'a [C]); 2],
}

impl<C: Cost> Detour<C::Sum> for ByCost<'_, C> {
    fn find(
        &self,
        ends: (u32, u32),
        node: impl Fn(u32) -> bool,
        edge: impl Fn(u32, u32) -> bool,
    ) -> Result<Option<(C::Sum, Vec<u32>)>> {
        meet_dijkstra(self.sides, ends, node, edge, Kept::Path)
    }
}

impl<S: Copy + PartialOrd> CheapestPaths<S> {
    /// The paths from `source` to `target`, nodes of `g`. `InvalidArgument` if one of them is not.
    pub fn new(
        g: Neighbors<'_>,
        directed: bool,
        source: usize,
        target: usize,
    ) -> Result<CheapestPaths<S>> {
        g.check([source, target])?;
        Ok(CheapestPaths {
            source: source as u32,
            target: target as u32,
            directed,
            given: Vec::new(),
            waiting: Queue::new(),
            known: HashSet::new(),
            done: false,
        })
    }

    fn advance<E: From<crate::Error>>(
        &mut self,
        n: usize,
        detour: &impl Detour<S>,
        mut whole: impl FnMut(&[u32], S) -> std::result::Result<S, E>,
    ) -> std::result::Result<Option<Vec<u32>>, E> {
        if self.done {
            return Ok(None);
        }
        // Until the next path is there, nothing comes behind this one: not after an error either.
        self.done = true;
        match self.given.last() {
            None => {
                let first = detour.find((self.source, self.target), |_| true, |_, _| true)?;
                if let Some((cost, path)) = first {
                    self.known.insert(path.clone());
                    self.waiting.push(cost, path);
                }
            }
            Some(last) => {
                let mut avoided = vec![false; n];
                let mut used = HashSet::new();
                // The paths that begin like the last one, up to the node where the next one can part.
                let mut alike: Vec<&Vec<u32>> = self.given.iter().collect();
                for i in 1..last.len() {
                    let root = &last[..i];
                    let spur = root[i - 1];
                    alike.retain(|path| path.get(i - 1) == Some(&spur));
                    for next in alike.iter().filter_map(|path| path.get(i)) {
                        used.insert((spur, *next));
                        if !self.directed {
                            used.insert((*next, spur));
                        }
                    }
                    let free = |v: u32| !avoided[v as usize];
                    let unused = |u: u32, v: u32| !used.contains(&(u, v));
                    let found = detour.find((spur, self.target), free, unused)?;
                    if let Some((cost, rest)) = found {
                        let cost = whole(root, cost)?;
                        let path = [&root[..i - 1], &rest].concat();
                        if self.known.insert(path.clone()) {
                            self.waiting.push(cost, path);
                        }
                    }
                    avoided[spur as usize] = true;
                }
            }
        }
        let Some((_, path)) = self.waiting.pop() else {
            return Ok(None);
        };
        self.known.remove(&path);
        self.given.push(path.clone());
        self.done = false;
        Ok(Some(path))
    }
}

impl CheapestPaths<u64> {
    /// The next path, counting edges. `out` and `inc` are the outgoing and the incoming lists, always the
    /// same ones. `O(n (n + m))`.
    pub fn next_by_hops(
        &mut self,
        out: Neighbors<'_>,
        inc: Neighbors<'_>,
    ) -> Result<Option<Vec<u32>>> {
        let detour = ByHops { out, inc };
        self.advance(out.node_count(), &detour, |root, rest| {
            Ok(root.len() as u64 - 1 + rest)
        })
    }
}

impl<S: Copy + PartialOrd> CheapestPaths<S> {
    /// The next path by cost, about which [`super::dijkstra`] says more. `out` and `inc` are the outgoing and
    /// the incoming lists, always the same ones, each with its costs. `sum` adds up the costs of edges: how
    /// it rounds decides which of two paths comes first that would cost the same. `O(n (n + m) log n)`.
    pub fn next_by_cost<C: Cost<Sum = S>, E: From<crate::Error>>(
        &mut self,
        out: (Neighbors<'_>, &[C]),
        inc: (Neighbors<'_>, &[C]),
        mut sum: impl FnMut(&[C]) -> std::result::Result<S, E>,
    ) -> std::result::Result<Option<Vec<u32>>, E> {
        for (g, costs) in [out, inc] {
            g.check_costs(costs)?;
        }
        let detour = ByCost { sides: [out, inc] };
        self.advance(out.0.node_count(), &detour, |root, rest| {
            let costs = super::costs_along(out.0, out.1, root)?.unwrap_or_default();
            Ok(C::join(sum(&costs)?, rest))
        })
    }
}

//! Searches that follow edges instead of nodes.

use std::collections::VecDeque;
use std::mem;

use super::Neighbors;
use crate::cancel::Ticker;
use crate::error::{Error, Result};

/// Which edges a search follows from a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Along {
    /// Those that leave it.
    Out,
    /// Those that enter it.
    In,
    /// First those that leave it, then those that enter it.
    Both,
}

/// An edge that a search has followed: from which node to which, its number, and whether against its direction.
pub type Followed = (u32, u32, usize, bool);

/// The edges of a graph as the searches of this module follow them. Beside the entries of both lists stand the
/// numbers of the edges, so that parallel edges differ and an edge is the same at both ends.
#[derive(Clone, Copy, Debug)]
pub struct EdgeLists<'a> {
    /// The outgoing lists.
    pub out: (Neighbors<'a>, &'a [usize]),
    /// The incoming lists.
    pub inc: (Neighbors<'a>, &'a [usize]),
    /// Which edges are followed.
    pub along: Along,
}

impl EdgeLists<'_> {
    /// The edge at place `at` of those that are followed from `v`.
    fn get(&self, v: usize, at: usize) -> Option<Followed> {
        let side = |(g, numbers): (Neighbors<'_>, &[usize]), at: usize, against| {
            let w = *g.of(v).get(at)?;
            Some((v as u32, w, numbers[g.entries(v).start + at], against))
        };
        match self.along {
            Along::Out => side(self.out, at, false),
            Along::In => side(self.inc, at, true),
            Along::Both => match at.checked_sub(self.out.0.of(v).len()) {
                None => side(self.out, at, false),
                Some(at) => side(self.inc, at, true),
            },
        }
    }

    /// How many numbers there are, for lists that belong together.
    fn check(&self, nodes: &[u32]) -> Result<usize> {
        self.out.0.check(nodes.iter().map(|&v| v as usize))?;
        self.inc.0.check(self.out.0.node_count().checked_sub(1))?;
        Ok(count(self.out.0, self.out.1)?.max(count(self.inc.0, self.inc.1)?))
    }
}

/// How many numbers there are beside the entries of lists. `InvalidArgument` unless there is one for each and none
/// is greater than their number.
fn count(g: Neighbors<'_>, numbers: &[usize]) -> Result<usize> {
    g.check_costs(numbers)?;
    match numbers.iter().max() {
        None => Ok(0),
        Some(&most) if most < numbers.len() => Ok(most + 1),
        Some(most) => Err(Error::InvalidArgument(format!(
            "the number {most} among those of {} entries",
            numbers.len()
        ))),
    }
}

/// The edges that a depth-first search follows from one of `nodes` after the other, each edge once.
pub fn edge_dfs(g: EdgeLists<'_>, nodes: &[u32]) -> Result<Vec<Followed>> {
    let mut found = Vec::new();
    let mut search = EdgeDfs::new(g, nodes)?;
    for &start in nodes {
        search.follow(start, |edge| {
            found.push(edge);
            Step::Down
        });
    }
    Ok(found)
}

/// What a depth-first search does behind an edge.
enum Step {
    /// It goes on from the other end.
    Down,
    /// It leaves the other end alone.
    Skip,
    Stop,
}

struct EdgeDfs<'a> {
    g: EdgeLists<'a>,
    /// Which edge of every node comes next.
    next: Vec<usize>,
    seen: Vec<bool>,
}

impl<'a> EdgeDfs<'a> {
    fn new(g: EdgeLists<'a>, nodes: &[u32]) -> Result<Self> {
        let edges = g.check(nodes)?;
        Ok(EdgeDfs {
            g,
            next: vec![0; g.out.0.node_count()],
            seen: vec![false; edges],
        })
    }

    /// Follows the edges from `start` that are not yet followed.
    fn follow(&mut self, start: u32, mut step: impl FnMut(Followed) -> Step) {
        let ticker = Ticker::new();
        let mut stack = vec![start];
        while let Some(&v) = stack.last() {
            ticker.tick();
            let at = &mut self.next[v as usize];
            let Some(edge) = self.g.get(v as usize, *at) else {
                stack.pop();
                continue;
            };
            *at += 1;
            if mem::replace(&mut self.seen[edge.2], true) {
                continue;
            }
            match step(edge) {
                Step::Down => stack.push(edge.1),
                Step::Skip => {}
                Step::Stop => return,
            }
        }
    }
}

/// The edges that a breadth-first search follows from all of `nodes`, each edge once.
pub fn edge_bfs(g: EdgeLists<'_>, nodes: &[u32]) -> Result<Vec<Followed>> {
    let edges = g.check(nodes)?;
    let ticker = Ticker::new();
    let mut found = Vec::new();
    let mut seen = vec![false; edges];
    let mut known = vec![false; g.out.0.node_count()];
    nodes.iter().for_each(|&v| known[v as usize] = true);
    let mut queue: VecDeque<u32> = nodes.iter().copied().collect();
    while let Some(v) = queue.pop_front() {
        let mut at = 0;
        while let Some(edge) = g.get(v as usize, at) {
            ticker.tick();
            at += 1;
            if !mem::replace(&mut known[edge.1 as usize], true) {
                queue.push_back(edge.1);
            }
            if !mem::replace(&mut seen[edge.2], true) {
                found.push(edge);
            }
        }
    }
    Ok(found)
}

/// The edges of the first cycle that a depth-first search from one of `nodes` after the other finds, None if
/// there is none.
pub fn find_cycle(g: EdgeLists<'_>, nodes: &[u32]) -> Result<Option<Vec<Followed>>> {
    let mut search = EdgeDfs::new(g, nodes)?;
    let n = g.out.0.node_count();
    // The nodes from which nothing leads to a cycle, and those of the path to the last edge.
    let mut explored = vec![false; n];
    let mut active = vec![false; n];
    for &start in nodes {
        if explored[start as usize] {
            continue;
        }
        let mut seen = vec![start];
        let mut path: Vec<Followed> = Vec::new();
        let mut closed = None;
        active[start as usize] = true;
        search.follow(start, |edge| {
            let (tail, head, ..) = edge;
            if explored[head as usize] {
                return Step::Skip;
            }
            // Back to the node from which this edge leads on.
            while let Some(&(_, last, ..)) = path.last()
                && last != tail
            {
                active[last as usize] = false;
                path.pop();
            }
            path.push(edge);
            if active[head as usize] {
                closed = Some(head);
                return Step::Stop;
            }
            active[head as usize] = true;
            seen.push(head);
            Step::Down
        });
        if let Some(head) = closed {
            let from = path.iter().position(|&(tail, ..)| tail == head);
            path.drain(..from.unwrap_or(0));
            return Ok(Some(path));
        }
        for v in seen {
            explored[v as usize] = true;
            active[v as usize] = false;
        }
    }
    Ok(None)
}

/// The steps of a walk from `source` along every edge that it can reach, as the method of Hierholzer gives them:
/// for each the node behind it, the node before it and the number of its edge, the last step first. `numbers`
/// has the numbers of the edges beside the entries of the lists. In an undirected graph, both ends of an edge
/// have the same one.
pub fn euler_walk(
    g: Neighbors<'_>,
    numbers: &[usize],
    source: usize,
) -> Result<Vec<(u32, u32, usize)>> {
    g.check([source])?;
    let ticker = Ticker::new();
    let mut used = vec![false; count(g, numbers)?];
    let mut next: Vec<usize> = (0..g.node_count()).map(|v| g.entries(v).start).collect();
    let mut steps = Vec::with_capacity(used.len());
    let mut stack = vec![(source as u32, 0)];
    let mut last: Option<(u32, usize)> = None;
    while let Some(&(v, edge)) = stack.last() {
        ticker.tick();
        let entries = g.entries(v as usize);
        let at = &mut next[v as usize];
        while *at < entries.end && used[numbers[*at]] {
            ticker.tick();
            *at += 1;
        }
        if *at < entries.end {
            used[numbers[*at]] = true;
            stack.push((g.of(v as usize)[*at - entries.start], numbers[*at]));
            continue;
        }
        if let Some((behind, edge)) = last {
            steps.push((behind, v, edge));
        }
        last = Some((v, edge));
        stack.pop();
    }
    Ok(steps)
}

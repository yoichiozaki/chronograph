//! Method A (conventional independent adjacency copy + fresh Dijkstra / BFS) and the
//! verification oracles. The oracles share no code with method A or with the library.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap, VecDeque};

use crate::workload::{BaseGraph, Edit, Scenario};

pub const UNREACHABLE: u64 = u64::MAX;

/// Conventional mutable adjacency lists, deep-copied per scenario.
#[derive(Clone)]
pub struct Conventional {
    pub adj: Vec<Vec<(u32, u64)>>,
    pub directed: bool,
}

impl Conventional {
    pub fn from_base(g: &BaseGraph) -> Self {
        Conventional {
            adj: g.adjacency(),
            directed: g.directed,
        }
    }

    fn set_arc(&mut self, u: u32, v: u32, w: Option<u64>) {
        let list = &mut self.adj[u as usize];
        let pos = list.iter().position(|a| a.0 == v);
        match (pos, w) {
            (Some(p), Some(w)) => list[p].1 = w,
            (Some(p), None) => {
                list.swap_remove(p);
            }
            (None, Some(w)) => list.push((v, w)),
            (None, None) => {}
        }
    }

    pub fn apply(&mut self, e: &Edit) {
        let (u, v, w) = match *e {
            Edit::Add(u, v, w) | Edit::Set(u, v, w) => (u, v, Some(w)),
            Edit::Remove(u, v) => (u, v, None),
        };
        self.set_arc(u, v, w);
        if !self.directed {
            self.set_arc(v, u, w);
        }
    }

    /// Binary-heap Dijkstra over dense integer IDs (ties by ID, which equals ID-string order).
    pub fn dijkstra(&self, s: u32) -> Vec<u64> {
        let mut dist = vec![UNREACHABLE; self.adj.len()];
        let mut heap = BinaryHeap::new();
        dist[s as usize] = 0;
        heap.push(Reverse((0u64, s)));
        while let Some(Reverse((d, x))) = heap.pop() {
            if d != dist[x as usize] {
                continue;
            }
            for &(y, w) in &self.adj[x as usize] {
                let nd = d + w;
                if nd < dist[y as usize] {
                    dist[y as usize] = nd;
                    heap.push(Reverse((nd, y)));
                }
            }
        }
        dist
    }

    /// Component labels by BFS (label = smallest-ID member visited first) and the count.
    pub fn components(&self) -> (Vec<u32>, usize) {
        let n = self.adj.len();
        let mut label = vec![u32::MAX; n];
        let mut count = 0;
        let mut queue = VecDeque::new();
        for s in 0..n {
            if label[s] != u32::MAX {
                continue;
            }
            count += 1;
            label[s] = s as u32;
            queue.push_back(s as u32);
            while let Some(x) = queue.pop_front() {
                for &(y, _) in &self.adj[x as usize] {
                    if label[y as usize] == u32::MAX {
                        label[y as usize] = s as u32;
                        queue.push_back(y);
                    }
                }
            }
        }
        (label, count)
    }
}

/// Independent oracle: base graph in CSR form plus per-scenario overrides.
pub struct Oracle {
    n: usize,
    directed: bool,
    offsets: Vec<usize>,
    targets: Vec<(u32, u64)>,
}

impl Oracle {
    pub fn new(g: &BaseGraph) -> Self {
        let mut deg = vec![0usize; g.n + 1];
        for &(u, v, _) in &g.edges {
            deg[u as usize] += 1;
            if !g.directed {
                deg[v as usize] += 1;
            }
        }
        let mut offsets = vec![0usize; g.n + 1];
        for i in 0..g.n {
            offsets[i + 1] = offsets[i] + deg[i];
        }
        let mut fill = offsets.clone();
        let mut targets = vec![(0u32, 0u64); offsets[g.n]];
        for &(u, v, w) in &g.edges {
            targets[fill[u as usize]] = (v, w);
            fill[u as usize] += 1;
            if !g.directed {
                targets[fill[v as usize]] = (u, w);
                fill[v as usize] += 1;
            }
        }
        Oracle {
            n: g.n,
            directed: g.directed,
            offsets,
            targets,
        }
    }

    /// Arc overrides of a scenario: `(u, v) -> Some(w)` (present) or `None` (absent).
    fn overrides(&self, sc: &Scenario) -> HashMap<(u32, u32), Option<u64>> {
        let mut o = HashMap::new();
        for e in sc.edits() {
            let (u, v, w) = match *e {
                Edit::Add(u, v, w) | Edit::Set(u, v, w) => (u, v, Some(w)),
                Edit::Remove(u, v) => (u, v, None),
            };
            o.insert((u, v), w);
            if !self.directed {
                o.insert((v, u), w);
            }
        }
        o
    }

    fn arcs<'a>(
        &'a self,
        x: u32,
        o: &'a HashMap<(u32, u32), Option<u64>>,
        extra: &'a HashMap<u32, Vec<(u32, u64)>>,
    ) -> impl Iterator<Item = (u32, u64)> + 'a {
        let base = self.targets[self.offsets[x as usize]..self.offsets[x as usize + 1]]
            .iter()
            .filter(move |(y, _)| !o.contains_key(&(x, *y)))
            .copied();
        base.chain(extra.get(&x).into_iter().flatten().copied())
    }

    fn extra(o: &HashMap<(u32, u32), Option<u64>>) -> HashMap<u32, Vec<(u32, u64)>> {
        let mut extra: HashMap<u32, Vec<(u32, u64)>> = HashMap::new();
        for (&(u, v), w) in o {
            if let Some(w) = w {
                extra.entry(u).or_default().push((v, *w));
            }
        }
        extra
    }

    /// Ordered-set Dijkstra (a different queue discipline from method A).
    pub fn distances(&self, sc: &Scenario, s: u32) -> Vec<u64> {
        let o = self.overrides(sc);
        let extra = Self::extra(&o);
        let mut dist = vec![UNREACHABLE; self.n];
        let mut frontier = BTreeSet::new();
        dist[s as usize] = 0;
        frontier.insert((0u64, s));
        while let Some((d, x)) = frontier.pop_first() {
            for (y, w) in self.arcs(x, &o, &extra) {
                let nd = d + w;
                let old = dist[y as usize];
                if nd < old {
                    if old != UNREACHABLE {
                        frontier.remove(&(old, y));
                    }
                    dist[y as usize] = nd;
                    frontier.insert((nd, y));
                }
            }
        }
        dist
    }

    /// Union-find components of the scenario graph: representative per node and count.
    pub fn components(&self, sc: &Scenario) -> (Vec<u32>, usize) {
        let o = self.overrides(sc);
        let extra = Self::extra(&o);
        let mut parent: Vec<u32> = (0..self.n as u32).collect();
        fn find(p: &mut [u32], mut x: u32) -> u32 {
            while p[x as usize] != x {
                p[x as usize] = p[p[x as usize] as usize];
                x = p[x as usize];
            }
            x
        }
        let mut count = self.n;
        for x in 0..self.n as u32 {
            for (y, _) in self.arcs(x, &o, &extra) {
                let (a, b) = (find(&mut parent, x), find(&mut parent, y));
                if a != b {
                    parent[a.max(b) as usize] = a.min(b);
                    count -= 1;
                }
            }
        }
        let reps = (0..self.n as u32).map(|x| find(&mut parent, x)).collect();
        (reps, count)
    }
}

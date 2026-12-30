//! Independent test oracles: plain-map graph model, Bellman-Ford, reference traversals.
//! Nothing here calls the production algorithms.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use chronograph_core::{Graph, Snapshot};

/// Without optimization the longest tests with random cases, which take five times as long then, do only
/// one in this many. The cases are the same in every run, and the optimized tests do all of them
/// (`cargo test --profile release-tests`).
pub const ONE_IN: usize = if cfg!(debug_assertions) { 4 } else { 1 };

/// A thread with a stack of so many MiB, as small as the ones that programs meet: WebAssembly has 1, and
/// so has a main thread on Windows. `CHRONOGRAPH_TEST_STACK_KIB` replaces the size: the program with all
/// mutants (scripts/mutation_controls.py) needs more, since a frame there has room for every version of
/// the function.
pub fn small_stack(mib: usize) -> std::thread::Builder {
    let kib = std::env::var("CHRONOGRAPH_TEST_STACK_KIB");
    let kib = kib.map_or(mib << 10, |n| n.parse().unwrap());
    std::thread::Builder::new().stack_size(kib << 10)
}

/// Deterministic SplitMix64 generator (stable across platforms and versions).
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.below(i as u64 + 1) as usize;
            items.swap(i, j);
        }
    }
}

/// Logical graph content kept in ordinary ordered maps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Model {
    pub directed: bool,
    pub nodes: BTreeSet<String>,
    /// Undirected keys are stored with `u <= v`.
    pub edges: BTreeMap<(String, String), u64>,
}

impl Model {
    pub fn new(directed: bool) -> Self {
        Model {
            directed,
            ..Default::default()
        }
    }

    pub fn key(&self, u: &str, v: &str) -> (String, String) {
        if self.directed || u <= v {
            (u.to_string(), v.to_string())
        } else {
            (v.to_string(), u.to_string())
        }
    }

    pub fn arcs(&self) -> Vec<(String, String, u64)> {
        let mut out = Vec::new();
        for ((u, v), w) in &self.edges {
            out.push((u.clone(), v.clone(), *w));
            if !self.directed && u != v {
                out.push((v.clone(), u.clone(), *w));
            }
        }
        out
    }

    pub fn out_sorted(&self, u: &str) -> Vec<(String, u64)> {
        let mut out: Vec<(String, u64)> = self
            .arcs()
            .into_iter()
            .filter(|(a, _, _)| a == u)
            .map(|(_, b, w)| (b, w))
            .collect();
        out.sort();
        out
    }

    pub fn build(&self) -> Graph {
        let mut g = Graph::new(self.directed);
        g.add_nodes(self.nodes.iter()).unwrap();
        g.add_edges(
            self.edges
                .iter()
                .map(|((u, v), w)| (u.as_str(), v.as_str(), *w)),
        )
        .unwrap();
        g
    }

    /// Bellman-Ford with u128 arithmetic.
    pub fn distances(&self, source: &str) -> BTreeMap<String, Option<u128>> {
        let arcs = self.arcs();
        let mut d: BTreeMap<String, Option<u128>> =
            self.nodes.iter().map(|n| (n.clone(), None)).collect();
        d.insert(source.to_string(), Some(0));
        for _ in 0..self.nodes.len() {
            let mut changed = false;
            for (u, v, w) in &arcs {
                if let Some(du) = d[u] {
                    let nd = du + *w as u128;
                    if d[v].is_none_or(|dv| nd < dv) {
                        d.insert(v.clone(), Some(nd));
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        d
    }

    pub fn weight(&self, u: &str, v: &str) -> Option<u64> {
        self.edges.get(&self.key(u, v)).copied()
    }

    /// The same graph with every arc reversed (undirected graphs are unchanged).
    pub fn reversed(&self) -> Model {
        if !self.directed {
            return self.clone();
        }
        Model {
            directed: true,
            nodes: self.nodes.clone(),
            edges: self
                .edges
                .iter()
                .map(|((u, v), w)| ((v.clone(), u.clone()), *w))
                .collect(),
        }
    }

    /// Bellman-Ford distances *to* `target` along arc direction.
    pub fn distances_to(&self, target: &str) -> BTreeMap<String, Option<u128>> {
        self.reversed().distances(target)
    }

    /// Reference BFS with sorted neighbors.
    pub fn bfs(&self, s: &str) -> Vec<String> {
        let mut seen = BTreeSet::from([s.to_string()]);
        let mut order = Vec::new();
        let mut queue = std::collections::VecDeque::from([s.to_string()]);
        while let Some(x) = queue.pop_front() {
            for (y, _) in self.out_sorted(&x) {
                if seen.insert(y.clone()) {
                    queue.push_back(y);
                }
            }
            order.push(x);
        }
        order
    }

    /// Reference recursive DFS (small graphs only).
    pub fn dfs(&self, s: &str) -> Vec<String> {
        fn go(m: &Model, x: &str, seen: &mut BTreeSet<String>, order: &mut Vec<String>) {
            seen.insert(x.to_string());
            order.push(x.to_string());
            for (y, _) in m.out_sorted(x) {
                if !seen.contains(&y) {
                    go(m, &y, seen, order);
                }
            }
        }
        let mut seen = BTreeSet::new();
        let mut order = Vec::new();
        go(self, s, &mut seen, &mut order);
        order
    }

    /// Connected component of `root` (undirected reachability).
    pub fn component(&self, root: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::from([root.to_string()]);
        let mut stack = vec![root.to_string()];
        while let Some(x) = stack.pop() {
            for (u, v) in self.edges.keys() {
                for (a, b) in [(u, v), (v, u)] {
                    if a == &x && seen.insert(b.clone()) {
                        stack.push(b.clone());
                    }
                }
            }
        }
        seen
    }

    /// Nodes reachable from `root` along arcs (including `root`).
    pub fn reachable(&self, root: &str) -> BTreeSet<String> {
        let arcs = self.arcs();
        let mut seen = BTreeSet::from([root.to_string()]);
        let mut stack = vec![root.to_string()];
        while let Some(x) = stack.pop() {
            for (a, b, _) in &arcs {
                if a == &x && seen.insert(b.clone()) {
                    stack.push(b.clone());
                }
            }
        }
        seen
    }

    /// Strongly connected components by definition (mutual reachability), each sorted, ordered
    /// by smallest member.
    pub fn strong_components(&self) -> Vec<Vec<String>> {
        let reach: BTreeMap<String, BTreeSet<String>> = self
            .nodes
            .iter()
            .map(|n| (n.clone(), self.reachable(n)))
            .collect();
        let mut done = BTreeSet::new();
        let mut out = Vec::new();
        for n in &self.nodes {
            if done.contains(n) {
                continue;
            }
            let comp: Vec<String> = reach[n]
                .iter()
                .filter(|m| reach[*m].contains(n))
                .cloned()
                .collect();
            done.extend(comp.iter().cloned());
            out.push(comp);
        }
        out
    }

    /// Whether some directed cycle exists (self-loops count).
    pub fn has_cycle(&self) -> bool {
        self.edges.keys().any(|(u, v)| u == v)
            || self
                .strong_components()
                .iter()
                .any(|component| component.len() > 1)
    }

    /// Neighbors other than the node itself (undirected view).
    pub fn simple_neighbors(&self, n: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for (u, v) in self.edges.keys() {
            if u != v {
                if u == n {
                    out.insert(v.clone());
                }
                if v == n {
                    out.insert(u.clone());
                }
            }
        }
        out
    }

    /// Triangles by enumerating every node triple: total and per node.
    pub fn triangles(&self) -> (u64, BTreeMap<String, u64>) {
        let nodes: Vec<&String> = self.nodes.iter().collect();
        let adj: BTreeMap<&String, BTreeSet<String>> = nodes
            .iter()
            .map(|n| (*n, self.simple_neighbors(n)))
            .collect();
        let mut per: BTreeMap<String, u64> = nodes.iter().map(|n| ((*n).clone(), 0)).collect();
        let mut total = 0;
        for i in 0..nodes.len() {
            for j in i + 1..nodes.len() {
                for k in j + 1..nodes.len() {
                    let (a, b, c) = (nodes[i], nodes[j], nodes[k]);
                    if adj[a].contains(b) && adj[b].contains(c) && adj[a].contains(c) {
                        total += 1;
                        for x in [a, b, c] {
                            *per.get_mut(x).unwrap() += 1;
                        }
                    }
                }
            }
        }
        (total, per)
    }

    /// Edmonds–Karp on plain maps: maximum flow value and the nodes reachable from `s` in the
    /// final residual graph.
    pub fn max_flow(&self, s: &str, t: &str) -> (u128, Vec<String>) {
        let m = self;
        let mut cap: BTreeMap<(String, String), u128> = BTreeMap::new();
        for ((u, v), w) in &m.edges {
            if u == v {
                continue;
            }
            *cap.entry((u.clone(), v.clone())).or_default() += *w as u128;
            if !m.directed {
                *cap.entry((v.clone(), u.clone())).or_default() += *w as u128;
            }
        }
        let mut flow: BTreeMap<(String, String), i128> = BTreeMap::new();
        let residual = |cap: &BTreeMap<(String, String), u128>,
                        flow: &BTreeMap<(String, String), i128>,
                        a: &String,
                        b: &String| {
            let c = cap.get(&(a.clone(), b.clone())).copied().unwrap_or(0) as i128;
            c - flow.get(&(a.clone(), b.clone())).copied().unwrap_or(0)
        };
        let mut value = 0u128;
        loop {
            let mut parent: BTreeMap<String, String> = BTreeMap::new();
            let mut seen = BTreeSet::from([s.to_string()]);
            let mut queue = VecDeque::from([s.to_string()]);
            while let Some(x) = queue.pop_front() {
                for y in &m.nodes {
                    if !seen.contains(y) && residual(&cap, &flow, &x, y) > 0 {
                        seen.insert(y.clone());
                        parent.insert(y.clone(), x.clone());
                        queue.push_back(y.clone());
                    }
                }
            }
            if !seen.contains(t) {
                return (value, seen.into_iter().collect());
            }
            let mut path = vec![t.to_string()];
            while path.last().unwrap() != s {
                path.push(parent[path.last().unwrap()].clone());
            }
            path.reverse();
            let b = path
                .windows(2)
                .map(|w| residual(&cap, &flow, &w[0], &w[1]))
                .min()
                .unwrap();
            for w in path.windows(2) {
                *flow.entry((w[0].clone(), w[1].clone())).or_default() += b;
                *flow.entry((w[1].clone(), w[0].clone())).or_default() -= b;
            }
            value += b as u128;
        }
    }

    /// Core numbers by definition: the `k`-core is what remains after repeatedly deleting nodes
    /// with fewer than `k` neighbors; a node's core number is the largest `k` whose core keeps
    /// it.
    pub fn core_numbers(&self) -> BTreeMap<String, u32> {
        let adj: BTreeMap<String, BTreeSet<String>> = self
            .nodes
            .iter()
            .map(|n| (n.clone(), self.simple_neighbors(n)))
            .collect();
        let mut core: BTreeMap<String, u32> = self.nodes.iter().map(|n| (n.clone(), 0)).collect();
        for k in 1.. {
            let mut alive: BTreeSet<String> = self.nodes.clone();
            loop {
                let weak: Vec<String> = alive
                    .iter()
                    .filter(|n| adj[*n].iter().filter(|m| alive.contains(*m)).count() < k)
                    .cloned()
                    .collect();
                if weak.is_empty() {
                    break;
                }
                for n in weak {
                    alive.remove(&n);
                }
            }
            if alive.is_empty() {
                break;
            }
            for n in alive {
                core.insert(n, k as u32);
            }
        }
        core
    }
}

/// Logical content of a snapshot as plain data.
pub fn content(s: &Snapshot) -> (Vec<String>, Vec<(String, String, u64)>) {
    (
        s.nodes().iter().map(|n| n.to_string()).collect(),
        s.edges()
            .into_iter()
            .map(|(u, v, w)| (u.to_string(), v.to_string(), w))
            .collect(),
    )
}

pub fn model_content(m: &Model) -> (Vec<String>, Vec<(String, String, u64)>) {
    (
        m.nodes.iter().cloned().collect(),
        m.edges
            .iter()
            .map(|((u, v), w)| (u.clone(), v.clone(), *w))
            .collect(),
    )
}

/// Checks that `path` is a valid simple walk from `source` to `target` whose cost is `dist`.
pub fn assert_witness(m: &Model, source: &str, target: &str, path: &[impl AsRef<str>], dist: u128) {
    assert_eq!(
        path.first().map(AsRef::as_ref),
        Some(source),
        "witness must start at the source"
    );
    assert_eq!(
        path.last().map(AsRef::as_ref),
        Some(target),
        "witness must end at the target"
    );
    let set: BTreeSet<&str> = path.iter().map(AsRef::as_ref).collect();
    assert_eq!(
        set.len(),
        path.len(),
        "witness repeats a vertex: {:?}",
        path.iter().map(AsRef::as_ref).collect::<Vec<_>>()
    );
    let mut cost = 0u128;
    for pair in path.windows(2) {
        let w = m
            .weight(pair[0].as_ref(), pair[1].as_ref())
            .unwrap_or_else(|| {
                panic!(
                    "witness uses a missing edge {:?}",
                    (pair[0].as_ref(), pair[1].as_ref())
                )
            });
        cost += w as u128;
    }
    assert_eq!(cost, dist, "witness cost differs from distance");
}

/// Random model with `n` nodes and about `m` edges.
pub fn random_model(rng: &mut Rng, directed: bool, n: usize, m: usize, max_w: u64) -> Model {
    let mut model = Model::new(directed);
    for i in 0..n {
        model.nodes.insert(format!("v{i:03}"));
    }
    let names: Vec<String> = model.nodes.iter().cloned().collect();
    for _ in 0..m {
        let u = rng.pick(&names).clone();
        let v = rng.pick(&names).clone();
        let key = model.key(&u, &v);
        let w = rng.below(max_w + 1);
        model.edges.entry(key).or_insert(w);
    }
    model
}

/// The standard three-way merge of plain models: per key, a side that did not change the key
/// yields the other side's value; equal values agree; anything else conflicts. The result must
/// then be a valid graph.
pub fn three_way(base: &Model, ours: &Model, theirs: &Model) -> Option<Model> {
    fn pick<T: PartialEq + Clone>(b: T, o: T, t: T) -> Option<T> {
        if o == b || o == t {
            Some(t)
        } else if t == b {
            Some(o)
        } else {
            None
        }
    }
    let mut out = Model::new(base.directed);
    let nodes: BTreeSet<&String> = base
        .nodes
        .iter()
        .chain(&ours.nodes)
        .chain(&theirs.nodes)
        .collect();
    for n in nodes {
        let present = |m: &Model| m.nodes.contains(n);
        if pick(present(base), present(ours), present(theirs))? {
            out.nodes.insert(n.clone());
        }
    }
    let keys: BTreeSet<&(String, String)> = base
        .edges
        .keys()
        .chain(ours.edges.keys())
        .chain(theirs.edges.keys())
        .collect();
    for k in keys {
        let value = |m: &Model| m.edges.get(k).copied();
        if let Some(w) = pick(value(base), value(ours), value(theirs))? {
            out.edges.insert(k.clone(), w);
        }
    }
    let valid = out
        .edges
        .keys()
        .all(|(u, v)| out.nodes.contains(u) && out.nodes.contains(v));
    valid.then_some(out)
}

/// Whether `run` takes time about linear in the size it is given: eight times the size takes as long
/// as eight runs, or 8 times as long if every item is compared with all before it. Three times as long
/// passes, because the caches may hold only the small size. Other processes can only slow a run down, so
/// the fastest of several attempts counts, with more and more time between them.
pub fn grows_linearly(n: usize, run: &dyn Fn(usize) -> std::time::Duration) -> bool {
    let (mut small, mut large) = (std::time::Duration::MAX, std::time::Duration::MAX);
    (0..12).any(|attempt| {
        std::thread::sleep(std::time::Duration::from_millis(20) * attempt);
        small = small.min((0..8).map(|_| run(n)).sum());
        large = large.min(run(8 * n));
        large < small * 3
    })
}

//! Deterministic workload and edit-plan generation.
//!
//! RNG: SplitMix64 (Steele, Lea & Flood 2014) with the constants below; every random choice is
//! derived from `(seed, purpose, index)` so plans are reproducible across platforms. Node IDs
//! are `v` followed by a 7-digit zero-padded index, so lexicographic order equals numeric order
//! and every method uses the same tie order.
//!
//! Generator versions (`--generator`); a seed reproduces the same graphs and plans only within
//! one version, so every result records the version that produced it:
//!
//! * `gen-v1` (the runs of 0.1–0.3): generates 2% more raw edges than requested, then
//!   normalizes, removes self-loops and duplicates and only trims an excess, so a workload can
//!   end up with fewer logical edges than requested (undirected grids collapse both orientations
//!   of every structural pair).
//! * `gen-v2` (the default): keeps drawing distinct non-loop edges until the requested number of
//!   logical edges is reached; a workload whose structure alone exceeds the request, or whose
//!   candidates run out, keeps its actual count, which every result reports next to the request.

use std::collections::{BinaryHeap, HashMap, HashSet};

/// A generator version (see the module documentation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    V1,
    V2,
}

impl Generator {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "gen-v1" | "gen-v1/splitmix64" => Ok(Generator::V1),
            "gen-v2" | "gen-v2/splitmix64" => Ok(Generator::V2),
            other => Err(format!(
                "--generator must be gen-v1 or gen-v2, not {other:?}"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Generator::V1 => "gen-v1/splitmix64",
            Generator::V2 => "gen-v2/splitmix64",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64, purpose: u64, index: u64) -> Self {
        let mut r = Rng(seed
            ^ purpose.wrapping_mul(0xA076_1D64_78BD_642F)
            ^ index.wrapping_mul(0xE703_7ED1_A0B4_28DB));
        r.next_u64();
        r
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (n > 0); the tiny modulo bias is irrelevant for workload generation.
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    pub fn range(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
        lo + self.below(hi_inclusive - lo + 1)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Profile {
    pub name: &'static str,
    pub vertices: usize,
    pub edges: usize,
    pub siblings: usize,
    pub edits: usize,
}

pub const PROFILES: [Profile; 3] = [
    Profile {
        name: "smoke",
        vertices: 1_000,
        edges: 5_000,
        siblings: 10,
        edits: 5,
    },
    Profile {
        name: "standard",
        vertices: 50_000,
        edges: 300_000,
        siblings: 100,
        edits: 30,
    },
    Profile {
        name: "target",
        vertices: 1_000_000,
        edges: 10_000_000,
        siblings: 1_000,
        edits: 100,
    },
];

pub const WORKLOADS: [&str; 6] = ["ring", "grid", "components", "hub", "chain", "cfg"];
pub const SSSP_COHORTS: [&str; 6] = [
    "nonimproving",
    "local",
    "global",
    "decrease",
    "delete",
    "mixed",
];
pub const CONN_COHORTS: [&str; 2] = ["insert", "delete"];

pub fn node_name(i: u32) -> String {
    format!("v{i:07}")
}

/// Base graph as a unique edge list (undirected keys have `u < v`). No self-loops.
#[derive(Clone, Debug)]
pub struct BaseGraph {
    pub n: usize,
    pub directed: bool,
    pub source: u32,
    pub edges: Vec<(u32, u32, u64)>,
}

impl BaseGraph {
    pub fn key(&self, u: u32, v: u32) -> (u32, u32) {
        if self.directed || u < v {
            (u, v)
        } else {
            (v, u)
        }
    }

    /// Weight of `(u, v)` in the base graph (edges are sorted by key).
    pub fn weight(&self, u: u32, v: u32) -> Option<u64> {
        let k = self.key(u, v);
        self.edges
            .binary_search_by(|e| (e.0, e.1).cmp(&k))
            .ok()
            .map(|i| self.edges[i].2)
    }

    /// Arcs as adjacency lists (both orientations for undirected graphs).
    pub fn adjacency(&self) -> Vec<Vec<(u32, u64)>> {
        let mut adj = vec![Vec::new(); self.n];
        for &(u, v, w) in &self.edges {
            adj[u as usize].push((v, w));
            if !self.directed {
                adj[v as usize].push((u, w));
            }
        }
        adj
    }
}

fn finish(n: usize, directed: bool, source: u32, mut edges: Vec<(u32, u32, u64)>) -> BaseGraph {
    for e in &mut edges {
        if !directed && e.0 > e.1 {
            std::mem::swap(&mut e.0, &mut e.1);
        }
    }
    edges.retain(|e| e.0 != e.1);
    edges.sort_unstable_by_key(|e| (e.0, e.1));
    edges.dedup_by_key(|e| (e.0, e.1));
    BaseGraph {
        n,
        directed,
        source,
        edges,
    }
}

/// The structural edges of a workload (rings, chains, grid lattice, hub links), drawing their
/// weights from `rng` in the order `gen-v1` always used.
fn structural(workload: &str, n: usize, rng: &mut Rng) -> Vec<(u32, u32, u64)> {
    let n32 = n as u32;
    let mut edges = Vec::new();
    match workload {
        // Sparse ring (source reaches everything) plus random forward shortcuts.
        "ring" => {
            for i in 0..n32 {
                edges.push((i, (i + 1) % n32, rng.range(1, 10)));
            }
        }
        // Directed grid (right/down/left/up) plus local random arcs within a 3x3 window.
        "grid" => {
            let side = (n as f64).sqrt().ceil() as u32;
            let at = |r: u32, c: u32| r * side + c;
            for i in 0..n32 {
                let (r, c) = (i / side, i % side);
                for (dr, dc) in [(0i64, 1i64), (1, 0), (0, -1), (-1, 0)] {
                    let (nr, nc) = (r as i64 + dr, c as i64 + dc);
                    if nr >= 0 && nc >= 0 && (nr as u32) < side && (nc as u32) < side {
                        let j = at(nr as u32, nc as u32);
                        if j < n32 {
                            edges.push((i, j, rng.range(1, 10)));
                        }
                    }
                }
            }
        }
        // Ten disconnected components; the source's component holds 10% of the vertices.
        "components" => {
            let size = n32.div_ceil(10);
            for i in 0..n32 {
                let base = (i / size) * size;
                let len = size.min(n32 - base);
                edges.push((i, base + (i - base + 1) % len, rng.range(1, 10)));
            }
        }
        // Hubs in a ring; every spoke links to and from one hub; random spoke-spoke arcs.
        "hub" => {
            let hubs = (n32 / 1000).max(2);
            for h in 0..hubs {
                edges.push((h, (h + 1) % hubs, rng.range(1, 5)));
            }
            for s in hubs..n32 {
                let h = rng.below(hubs as u64) as u32;
                edges.push((h, s, rng.range(1, 20)));
                edges.push((s, h, rng.range(1, 20)));
            }
        }
        // A weighted chain plus forward jumps that are never shortcuts (weight > chain cost).
        "chain" => {
            for i in 1..n32 {
                edges.push((i - 1, i, rng.range(1, 3)));
            }
        }
        // Control flow: procedures of `PROCEDURE` nodes, each a fall-through chain, all called by
        // the entry (node 0); extra arcs stay inside one region (see `cfg_region`).
        "cfg" => {
            for start in (1..n32).step_by(PROCEDURE as usize) {
                edges.push((0, start, rng.range(1, 10)));
                for i in start + 1..(start + PROCEDURE).min(n32) {
                    edges.push((i - 1, i, rng.range(1, 10)));
                }
            }
        }
        other => panic!("unknown workload {other}"),
    }
    edges
}

/// Nodes per procedure and per region of the `cfg` workload.
const PROCEDURE: u32 = 128;
const REGION: u32 = 16;

/// The region of `cfg` node `u > 0`: its procedure's chain is cut into regions of `REGION`
/// nodes, each also holding the first node of the next region (its exit). Arcs inside one region
/// (forward branches and early exits, loops back to an earlier node) keep every region's first
/// node a dominator of the rest of its procedure, so each procedure's dominator tree is a chain
/// of region heads with small, varied subtrees, like the control flow of structured code.
fn cfg_region(n: u32, u: u32) -> (u32, u32) {
    let start = 1 + (u - 1) / PROCEDURE * PROCEDURE;
    let end = (start + PROCEDURE).min(n) - 1;
    let lo = start + (u - start) / REGION * REGION;
    (lo, (lo + REGION).min(end))
}

/// One random extra edge candidate of a workload (`None`: the draw fell outside the grid).
fn extra(workload: &str, n: usize, rng: &mut Rng) -> Option<(u32, u32, u64)> {
    let n32 = n as u32;
    match workload {
        "ring" => {
            let u = rng.below(n as u64) as u32;
            let hop = rng.range(2, (n as u64 / 20).max(3));
            Some((u, ((u as u64 + hop) % n as u64) as u32, rng.range(5, 60)))
        }
        "grid" => {
            let side = (n as f64).sqrt().ceil() as u32;
            let i = rng.below(n as u64) as u32;
            let (r, c) = ((i / side) as i64, (i % side) as i64);
            let (nr, nc) = (
                r + rng.range(0, 6) as i64 - 3,
                c + rng.range(0, 6) as i64 - 3,
            );
            if nr >= 0 && nc >= 0 && (nr as u32) < side && (nc as u32) < side {
                let j = nr as u32 * side + nc as u32;
                if j < n32 {
                    return Some((i, j, rng.range(3, 30)));
                }
            }
            None
        }
        "components" => {
            let size = n32.div_ceil(10);
            let i = rng.below(n as u64) as u32;
            let base = (i / size) * size;
            let len = size.min(n32 - base);
            Some((i, base + rng.below(len as u64) as u32, rng.range(5, 60)))
        }
        "hub" => {
            let hubs = (n32 / 1000).max(2);
            let u = rng.range(hubs as u64, n as u64 - 1) as u32;
            let v = rng.range(hubs as u64, n as u64 - 1) as u32;
            Some((u, v, rng.range(10, 80)))
        }
        "chain" => {
            let u = rng.below(n as u64 - 2) as u32;
            let hop = rng.range(2, 40);
            let v = (u as u64 + hop).min(n as u64 - 1) as u32;
            Some((u, v, hop * 3 + rng.range(1, 10)))
        }
        "cfg" => {
            if n < 3 {
                return None;
            }
            let u = rng.range(1, n as u64 - 1) as u32;
            let (lo, hi) = cfg_region(n32, u);
            let v = rng.range(lo.into(), hi.into()) as u32;
            (v != u).then(|| (u, v, rng.range(1, 10)))
        }
        other => panic!("unknown workload {other}"),
    }
}

/// Generates one of [`WORKLOADS`] with `n` vertices and `m` requested logical edges (exactly `m`
/// under `gen-v2` when the workload allows it; see the module documentation).
pub fn generate(
    generator: Generator,
    workload: &str,
    n: usize,
    m: usize,
    seed: u64,
    directed: bool,
) -> BaseGraph {
    match generator {
        Generator::V1 => generate_v1(workload, n, m, seed, directed),
        Generator::V2 => generate_v2(workload, n, m, seed, directed),
    }
}

/// Upper bound on extra-edge draws per requested edge under `gen-v2` before a workload is
/// reported with fewer edges than requested.
const DRAWS_PER_EDGE: usize = 64;

fn generate_v2(workload: &str, n: usize, m: usize, seed: u64, directed: bool) -> BaseGraph {
    let mut rng = Rng::new(seed, 1, workload.len() as u64);
    let mut seen = HashSet::new();
    let mut edges = Vec::with_capacity(m);
    let mut add = |(u, v, w): (u32, u32, u64), edges: &mut Vec<(u32, u32, u64)>| {
        let key = if directed || u < v { (u, v) } else { (v, u) };
        if u != v && seen.insert(key) {
            edges.push((key.0, key.1, w));
        }
    };
    for e in structural(workload, n, &mut rng) {
        add(e, &mut edges);
    }
    let mut draws = 0;
    while edges.len() < m && draws < m.saturating_mul(DRAWS_PER_EDGE) {
        draws += 1;
        if let Some(e) = extra(workload, n, &mut rng) {
            add(e, &mut edges);
        }
    }
    edges.sort_unstable_by_key(|e| (e.0, e.1));
    BaseGraph {
        n,
        directed,
        source: 0,
        edges,
    }
}

fn generate_v1(workload: &str, n: usize, m: usize, seed: u64, directed: bool) -> BaseGraph {
    let mut rng = Rng::new(seed, 1, workload.len() as u64);
    let mut edges = structural(workload, n, &mut rng);
    edges.reserve((m + m / 20).saturating_sub(edges.len()));
    while edges.len() < m + m / 50 {
        if let Some(e) = extra(workload, n, &mut rng) {
            edges.push(e);
        }
    }
    let mut g = finish(n, directed, 0, edges);
    // Trim to the requested edge count while keeping the structural edges (the first ones
    // generated are kept by sorting order only if they survive dedup; trimming removes random
    // extra edges deterministically).
    if g.edges.len() > m {
        let mut extra: Vec<usize> = (0..g.edges.len()).collect();
        let mut r = Rng::new(seed, 2, 0);
        for i in (1..extra.len()).rev() {
            let j = r.below(i as u64 + 1) as usize;
            extra.swap(i, j);
        }
        let structural = structural_keys(workload, n, &g);
        let mut keep = vec![true; g.edges.len()];
        let mut excess = g.edges.len() - m;
        for idx in extra {
            if excess == 0 {
                break;
            }
            let e = g.edges[idx];
            if !structural.contains_key(&(e.0, e.1)) {
                keep[idx] = false;
                excess -= 1;
            }
        }
        let mut i = 0;
        g.edges.retain(|_| {
            i += 1;
            keep[i - 1]
        });
    }
    g
}

/// Edges that keep the workload's intended reachability (rings, chains, hub links).
fn structural_keys(workload: &str, n: usize, g: &BaseGraph) -> HashMap<(u32, u32), ()> {
    let n32 = n as u32;
    let mut keys = HashMap::new();
    let mut add = |u: u32, v: u32| {
        keys.insert(g.key(u, v), ());
    };
    match workload {
        "ring" => (0..n32).for_each(|i| add(i, (i + 1) % n32)),
        "chain" => (1..n32).for_each(|i| add(i - 1, i)),
        "cfg" => {
            for start in (1..n32).step_by(PROCEDURE as usize) {
                add(0, start);
                for i in start + 1..(start + PROCEDURE).min(n32) {
                    add(i - 1, i);
                }
            }
        }
        "components" => {
            let size = n32.div_ceil(10);
            for i in 0..n32 {
                let base = (i / size) * size;
                let len = size.min(n32 - base);
                add(i, base + (i - base + 1) % len);
            }
        }
        "hub" => {
            let hubs = (n32 / 1000).max(2);
            for h in 0..hubs {
                add(h, (h + 1) % hubs);
            }
            for &(u, v, _) in &g.edges {
                if (u < hubs) != (v < hubs) {
                    add(u, v);
                }
            }
        }
        "grid" => {
            let side = (n as f64).sqrt().ceil() as u32;
            for i in 0..n32 {
                let (r, c) = (i / side, i % side);
                if c + 1 < side && i + 1 < n32 {
                    add(i, i + 1);
                }
                if r + 1 < side && i + side < n32 {
                    add(i, i + side);
                }
            }
        }
        _ => {}
    }
    keys
}

/// Shortest-path tree of the base graph (independent reference Dijkstra).
pub struct Tree {
    pub dist: Vec<Option<u64>>,
    pub parent: Vec<u32>,
    pub subtree: Vec<u32>,
    pub adj: Vec<Vec<(u32, u64)>>,
}

impl Tree {
    /// Number of vertices whose distance drops if `d(y)` drops by one: the vertices reachable
    /// from `y` over tight arcs (`d(x) + w = d(z)`), counted up to `cap + 1`.
    pub fn tight_region(&self, y: u32, cap: u32) -> u32 {
        let mut seen = std::collections::HashSet::from([y]);
        let mut stack = vec![y];
        while let Some(x) = stack.pop() {
            let Some(dx) = self.dist[x as usize] else {
                continue;
            };
            for &(z, w) in &self.adj[x as usize] {
                if self.dist[z as usize] == Some(dx + w) && seen.insert(z) {
                    if seen.len() as u32 > cap {
                        return cap + 1;
                    }
                    stack.push(z);
                }
            }
        }
        seen.len() as u32
    }
}

pub fn shortest_path_tree(g: &BaseGraph) -> Tree {
    let adj = g.adjacency();
    let n = g.n;
    let mut dist: Vec<Option<u64>> = vec![None; n];
    let mut parent = vec![u32::MAX; n];
    let mut heap = BinaryHeap::new();
    dist[g.source as usize] = Some(0);
    heap.push(std::cmp::Reverse((0u64, g.source)));
    while let Some(std::cmp::Reverse((d, x))) = heap.pop() {
        if dist[x as usize] != Some(d) {
            continue;
        }
        for &(y, w) in &adj[x as usize] {
            let nd = d + w;
            if dist[y as usize].is_none_or(|old| nd < old) {
                dist[y as usize] = Some(nd);
                parent[y as usize] = x;
                heap.push(std::cmp::Reverse((nd, y)));
            }
        }
    }
    // Subtree sizes by accumulating along parents in decreasing distance order.
    let mut order: Vec<u32> = (0..n as u32)
        .filter(|&i| dist[i as usize].is_some())
        .collect();
    order.sort_unstable_by_key(|&i| std::cmp::Reverse(dist[i as usize]));
    let mut subtree = vec![0u32; n];
    for &i in &order {
        subtree[i as usize] += 1;
        let p = parent[i as usize];
        if p != u32::MAX {
            subtree[p as usize] += subtree[i as usize];
        }
    }
    Tree {
        dist,
        parent,
        subtree,
        adj,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Add(u32, u32, u64),
    Remove(u32, u32),
    Set(u32, u32, u64),
}

/// One scenario: commits applied in order to a branch of the base version.
#[derive(Clone, Debug, Default)]
pub struct Scenario {
    pub commits: Vec<Vec<Edit>>,
    /// Edits the profile asked for. Fewer edits means the generator found no candidate for
    /// some of them: `gen-v1` drops such a draw, `gen-v2` retries it and reports the scenario
    /// as infeasible at the requested size only when the retries run out.
    pub requested: usize,
}

impl Scenario {
    /// The scenario of a plan for `requested` edits. The commits may hold fewer, never more: a run
    /// would measure other work than it reports.
    fn planned(commits: Vec<Vec<Edit>>, requested: usize) -> Self {
        let scenario = Scenario { commits, requested };
        let edits = scenario.edits().count();
        assert!(
            edits <= requested,
            "{edits} edits planned, {requested} requested"
        );
        scenario
    }

    pub fn edits(&self) -> impl Iterator<Item = &Edit> {
        self.commits.iter().flatten()
    }

    /// Requested edits the generator could not produce.
    pub fn missing_edits(&self) -> usize {
        self.requested.saturating_sub(self.edits().count())
    }

    /// Fingerprint of the commits and edits, in order.
    pub fn digest(&self) -> String {
        let mut f = Fingerprint::new();
        self.fingerprint(&mut f);
        f.hex()
    }

    fn fingerprint(&self, f: &mut Fingerprint) {
        f.u64(self.commits.len() as u64);
        for commit in &self.commits {
            f.u64(commit.len() as u64);
            for e in commit {
                let (tag, u, v, w) = match *e {
                    Edit::Add(u, v, w) => (0, u, v, w),
                    Edit::Remove(u, v) => (1, u, v, 0),
                    Edit::Set(u, v, w) => (2, u, v, w),
                };
                f.u64(tag);
                f.u64(u64::from(u));
                f.u64(u64::from(v));
                f.u64(w);
            }
        }
    }
}

/// FNV-1a (64-bit) over a canonical encoding of generated inputs. Reports compare these
/// fingerprints to prove that every method and repetition measured the same graph, probes and
/// edits; it detects accidental differences and is not a cryptographic hash.
#[derive(Clone, Copy, Debug)]
pub struct Fingerprint(u64);

impl Fingerprint {
    pub fn new() -> Self {
        Fingerprint(0xCBF2_9CE4_8422_2325)
    }

    pub fn bytes(&mut self, data: &[u8]) {
        for &b in data {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
        }
    }

    pub fn u64(&mut self, x: u64) {
        self.bytes(&x.to_le_bytes());
    }

    pub fn hex(self) -> String {
        format!("{:016x}", self.0)
    }
}

impl Default for Fingerprint {
    fn default() -> Self {
        Self::new()
    }
}

/// Fingerprint of a whole plan: the base graph, the probe vertices and every scenario of every
/// cohort (in order), including scenarios a retain limit leaves unmeasured.
pub fn plan_digest(g: &BaseGraph, probes: &[u32], cohorts: &[(String, Vec<Scenario>)]) -> String {
    let mut f = Fingerprint::new();
    f.u64(g.n as u64);
    f.u64(u64::from(g.directed));
    f.u64(u64::from(g.source));
    f.u64(g.edges.len() as u64);
    for &(u, v, w) in &g.edges {
        f.u64(u64::from(u));
        f.u64(u64::from(v));
        f.u64(w);
    }
    f.u64(probes.len() as u64);
    for &p in probes {
        f.u64(u64::from(p));
    }
    f.u64(cohorts.len() as u64);
    for (name, plan) in cohorts {
        f.u64(name.len() as u64);
        f.bytes(name.as_bytes());
        f.u64(plan.len() as u64);
        for sc in plan {
            sc.fingerprint(&mut f);
        }
    }
    f.hex()
}

/// Tracks scenario-local edge state on top of the base graph so every edit is valid.
struct Overlay<'g> {
    base: &'g BaseGraph,
    local: HashMap<(u32, u32), Option<u64>>,
}

impl<'g> Overlay<'g> {
    fn new(base: &'g BaseGraph) -> Self {
        Overlay {
            base,
            local: HashMap::new(),
        }
    }

    fn weight(&self, u: u32, v: u32) -> Option<u64> {
        match self.local.get(&self.base.key(u, v)) {
            Some(w) => *w,
            None => self.base.weight(u, v),
        }
    }

    fn apply(&mut self, e: Edit) {
        match e {
            Edit::Add(u, v, w) | Edit::Set(u, v, w) => {
                self.local.insert(self.base.key(u, v), Some(w))
            }
            Edit::Remove(u, v) => self.local.insert(self.base.key(u, v), None),
        };
    }
}

fn random_reachable(rng: &mut Rng, t: &Tree) -> Option<u32> {
    for _ in 0..1000 {
        let v = rng.below(t.dist.len() as u64) as u32;
        if t.dist[v as usize].is_some() {
            return Some(v);
        }
    }
    None
}

fn random_edge(rng: &mut Rng, g: &BaseGraph, ov: &Overlay<'_>) -> Option<(u32, u32, u64)> {
    for _ in 0..1000 {
        let (u, v, _) = g.edges[rng.below(g.edges.len() as u64) as usize];
        if let Some(w) = ov.weight(u, v) {
            return Some((u, v, w));
        }
    }
    None
}

/// A non-improving insertion: `d(u) + w >= d(v)` for reachable endpoints (or an unreachable tail).
fn nonimproving(rng: &mut Rng, g: &BaseGraph, t: &Tree, ov: &Overlay<'_>) -> Option<Edit> {
    for _ in 0..1000 {
        let u = rng.below(g.n as u64) as u32;
        let v = rng.below(g.n as u64) as u32;
        if u == v || ov.weight(u, v).is_some() {
            continue;
        }
        let w = match (t.dist[u as usize], t.dist[v as usize]) {
            (Some(du), Some(dv)) => dv.saturating_sub(du) + 1 + rng.below(5),
            (None, _) => rng.range(1, 50),
            (Some(_), None) => continue, // would newly reach v
        };
        return Some(Edit::Add(u, v, w));
    }
    None
}

/// A local improvement that lowers `d(y)` by exactly one for a vertex whose tight region (see
/// [`Tree::tight_region`]) holds at most `max_subtree` vertices.
fn local_improvement(
    rng: &mut Rng,
    g: &BaseGraph,
    t: &Tree,
    ov: &Overlay<'_>,
    max_subtree: u32,
) -> Option<Edit> {
    for _ in 0..5000 {
        let y = random_reachable(rng, t)?;
        let dy = t.dist[y as usize]?;
        if y == g.source
            || t.subtree[y as usize] > max_subtree
            || dy < 2
            || t.tight_region(y, max_subtree) > max_subtree
        {
            continue;
        }
        let p = t.parent[y as usize];
        if rng.below(2) == 0 {
            // Decrease the tree arc into y by one.
            if let Some(w) = ov.weight(p, y)
                && w >= 1
                && t.dist[p as usize].is_some_and(|dp| dp + w == dy)
            {
                return Some(Edit::Set(p, y, w - 1));
            }
        }
        // Insert a slightly cheaper arc from an ancestor 2-4 levels up.
        let mut u = p;
        for _ in 0..rng.range(1, 3) {
            let up = t.parent[u as usize];
            if up == u32::MAX {
                break;
            }
            u = up;
        }
        let du = t.dist[u as usize]?;
        if u != y && dy > du && ov.weight(u, y).is_none() {
            return Some(Edit::Add(u, y, dy - du - 1));
        }
    }
    None
}

/// Draws of one edit before `gen-v2` reports a scenario as infeasible at its requested size
/// (each draw is a full candidate search; `gen-v1` made one draw and dropped failures).
const EDIT_DRAWS: usize = 64;

impl Generator {
    fn edit_draws(self) -> usize {
        match self {
            Generator::V1 => 1,
            Generator::V2 => EDIT_DRAWS,
        }
    }
}

/// Generates `siblings` scenarios of `edits` edits for `cohort` (SSSP cohorts).
pub fn sssp_plan(
    generator: Generator,
    g: &BaseGraph,
    t: &Tree,
    cohort: &str,
    siblings: usize,
    edits: usize,
    seed: u64,
) -> Vec<Scenario> {
    let local_cap = ((g.n as f64 * 0.01) / edits as f64).max(1.0) as u32;
    let draws = generator.edit_draws();
    (0..siblings)
        .map(|s| {
            let mut rng = Rng::new(
                seed,
                100 + cohort.len() as u64 * 7 + cohort.as_bytes()[0] as u64,
                s as u64,
            );
            let mut ov = Overlay::new(g);
            let mut commits: Vec<Vec<Edit>> = vec![Vec::new()];
            let push = |ov: &mut Overlay<'_>, commits: &mut Vec<Vec<Edit>>, e: Option<Edit>| {
                if let Some(e) = e {
                    ov.apply(e);
                    commits.last_mut().unwrap().push(e);
                }
            };
            match cohort {
                "nonimproving" => {
                    for _ in 0..edits {
                        let e = (0..draws).find_map(|_| nonimproving(&mut rng, g, t, &ov));
                        push(&mut ov, &mut commits, e);
                    }
                }
                "local" => {
                    for _ in 0..edits {
                        let e = (0..draws)
                            .find_map(|_| local_improvement(&mut rng, g, t, &ov, local_cap));
                        push(&mut ov, &mut commits, e);
                    }
                }
                "global" => {
                    // One shortcut from the source into a large subtree, then non-improving edits.
                    let mut best: Option<(u32, u32)> = None;
                    for _ in 0..draws {
                        for _ in 0..200 {
                            if let Some(x) = random_reachable(&mut rng, t) {
                                let dx = t.dist[x as usize].unwrap_or(0);
                                if x != g.source && dx > 0 && ov.weight(g.source, x).is_none() {
                                    let s = t.subtree[x as usize];
                                    if best.is_none_or(|(_, bs)| s > bs) {
                                        best = Some((x, s));
                                    }
                                }
                            }
                        }
                        if best.is_some() {
                            break;
                        }
                    }
                    if let Some((x, _)) = best {
                        push(&mut ov, &mut commits, Some(Edit::Add(g.source, x, 0)));
                    }
                    for _ in 1..edits {
                        let e = (0..draws).find_map(|_| nonimproving(&mut rng, g, t, &ov));
                        push(&mut ov, &mut commits, e);
                    }
                }
                "decrease" => {
                    for _ in 0..edits {
                        let e = (0..draws).find_map(|_| {
                            random_edge(&mut rng, g, &ov)
                                .filter(|e| e.2 >= 2)
                                .map(|(u, v, w)| Edit::Set(u, v, w / 2))
                        });
                        push(&mut ov, &mut commits, e);
                    }
                }
                "delete" => {
                    // The first deletion removes a tree arc so the change is relevant.
                    if let Some(y) = (0..100 * draws).find_map(|_| {
                        random_reachable(&mut rng, t)
                            .filter(|&y| y != g.source && t.parent[y as usize] != u32::MAX)
                    }) {
                        push(
                            &mut ov,
                            &mut commits,
                            Some(Edit::Remove(t.parent[y as usize], y)),
                        );
                    }
                    for _ in 1..edits {
                        let e = (0..draws).find_map(|_| {
                            random_edge(&mut rng, g, &ov).map(|(u, v, _)| Edit::Remove(u, v))
                        });
                        push(&mut ov, &mut commits, e);
                    }
                }
                "mixed" => {
                    // One commit per phase: a third of the edits, a third, and the rest. Fewer than
                    // three edits leave out the last phases, so a single one is a local improvement.
                    let third = (edits / 3).max(1);
                    let local = third.min(edits);
                    let added = third.min(edits - local);
                    let reweighted = edits - local - added;
                    for _ in 0..local {
                        let e = (0..draws)
                            .find_map(|_| local_improvement(&mut rng, g, t, &ov, local_cap));
                        push(&mut ov, &mut commits, e);
                    }
                    if added > 0 {
                        commits.push(Vec::new());
                    }
                    for _ in 0..added {
                        let e = (0..draws).find_map(|_| nonimproving(&mut rng, g, t, &ov));
                        push(&mut ov, &mut commits, e);
                    }
                    if reweighted > 0 {
                        commits.push(Vec::new());
                    }
                    for i in 0..reweighted {
                        let increase = i == 0 && rng.below(2) == 0;
                        let e = (0..draws).find_map(|_| {
                            if increase {
                                random_edge(&mut rng, g, &ov)
                                    .map(|(u, v, w)| Edit::Set(u, v, w + 5))
                            } else {
                                random_edge(&mut rng, g, &ov)
                                    .filter(|e| e.2 >= 2)
                                    .map(|(u, v, w)| Edit::Set(u, v, w - 1))
                            }
                        });
                        push(&mut ov, &mut commits, e);
                    }
                }
                other => panic!("unknown cohort {other}"),
            }
            Scenario::planned(commits, edits)
        })
        .collect()
}

/// Connectivity cohorts on undirected graphs: random insertions (eligible) or deletions.
pub fn conn_plan(
    generator: Generator,
    g: &BaseGraph,
    cohort: &str,
    siblings: usize,
    edits: usize,
    seed: u64,
) -> Vec<Scenario> {
    let draws = generator.edit_draws();
    (0..siblings)
        .map(|s| {
            let mut rng = Rng::new(seed, 900 + cohort.len() as u64, s as u64);
            let mut ov = Overlay::new(g);
            let mut list = Vec::new();
            for _ in 0..edits {
                let e = match cohort {
                    "insert" => (0..1000 * draws).find_map(|_| {
                        let u = rng.below(g.n as u64) as u32;
                        let v = rng.below(g.n as u64) as u32;
                        (u != v && ov.weight(u, v).is_none())
                            .then(|| Edit::Add(u, v, rng.range(1, 9)))
                    }),
                    "delete" => (0..draws).find_map(|_| {
                        random_edge(&mut rng, g, &ov).map(|(u, v, _)| Edit::Remove(u, v))
                    }),
                    other => panic!("unknown connectivity cohort {other}"),
                };
                if let Some(e) = e {
                    ov.apply(e);
                    list.push(e);
                }
            }
            Scenario::planned(vec![list], edits)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_is_deterministic_and_unique() {
        let _serial = crate::serial();
        for generator in [Generator::V1, Generator::V2] {
            for directed in [true, false] {
                for w in WORKLOADS {
                    let a = generate(generator, w, 500, 2500, 7, directed);
                    let b = generate(generator, w, 500, 2500, 7, directed);
                    assert_eq!(a.edges, b.edges, "{w}");
                    assert!(
                        a.edges.len() <= 2500 && a.edges.len() > 1500,
                        "{w}: {}",
                        a.edges.len()
                    );
                    let mut keys: Vec<_> = a.edges.iter().map(|e| (e.0, e.1)).collect();
                    keys.dedup();
                    assert_eq!(keys.len(), a.edges.len());
                    assert!(
                        a.edges
                            .iter()
                            .all(|e| e.0 != e.1 && (directed || e.0 < e.1))
                    );
                }
            }
        }
    }

    #[test]
    fn gen_v2_reaches_the_requested_edge_count() {
        let _serial = crate::serial();
        // The smoke profile and the standard profile's density (6 edges per vertex).
        for (n, m) in [(1_000, 5_000), (2_500, 15_000)] {
            for directed in [true, false] {
                for w in WORKLOADS {
                    let g = generate(Generator::V2, w, n, m, 20261220, directed);
                    assert_eq!(g.edges.len(), m, "{w} directed={directed}");
                }
            }
        }
        // gen-v1 is kept unchanged for the published runs, shortfall included: the undirected
        // grid lost a third of its edges to collapsed orientations (3,021 of 5,000 on smoke).
        let v1 = generate(Generator::V1, "grid", 1_000, 5_000, 20261220, false);
        assert_eq!(v1.edges.len(), 3_021);
    }

    #[test]
    fn gen_v1_is_reproduced_exactly() {
        let _serial = crate::serial();
        // Fingerprints of the graphs of the published runs' generator, computed from the
        // `export` output of the implementation before gen-v2 existed (smoke size, seed
        // 20261220): the refactoring must not change a single edge or weight.
        let expected = [
            ("ring", true, "7809b98cadeaafeb"),
            ("grid", false, "c713d2829b51e1c3"),
            ("hub", true, "56b48367330b184f"),
        ];
        for (w, directed, digest) in expected {
            let g = generate(Generator::V1, w, 1_000, 5_000, 20261220, directed);
            assert_eq!(plan_digest(&g, &[], &[]), digest, "{w} directed={directed}");
        }
    }

    #[test]
    fn gen_v2_fills_every_requested_edit() {
        let _serial = crate::serial();
        for w in WORKLOADS {
            let g = generate(Generator::V2, w, 1_000, 5_000, 20261220, true);
            let t = shortest_path_tree(&g);
            for cohort in SSSP_COHORTS {
                for sc in sssp_plan(Generator::V2, &g, &t, cohort, 10, 5, 20261220) {
                    assert_eq!(
                        (sc.edits().count(), sc.missing_edits()),
                        (5, 0),
                        "{w}/{cohort}"
                    );
                }
            }
            let g = generate(Generator::V2, w, 1_000, 5_000, 20261220, false);
            for cohort in CONN_COHORTS {
                for sc in conn_plan(Generator::V2, &g, cohort, 10, 5, 20261220) {
                    assert_eq!(sc.missing_edits(), 0, "{w}/{cohort}");
                }
            }
        }
        // The case the published standard runs underfilled: local improvements on a chain,
        // where only the last vertices qualify. Retries recover every edit that exists, and the
        // rest is reported instead of silently dropped.
        let g = generate(Generator::V2, "chain", 20_000, 120_000, 20261220, true);
        let t = shortest_path_tree(&g);
        let v1 = sssp_plan(Generator::V1, &g, &t, "local", 10, 30, 20261220);
        let v2 = sssp_plan(Generator::V2, &g, &t, "local", 10, 30, 20261220);
        assert!(v1.iter().any(|sc| sc.missing_edits() > 0));
        for (old, new) in v1.iter().zip(&v2) {
            assert!(new.edits().count() >= old.edits().count());
            assert_eq!(new.edits().count() + new.missing_edits(), 30);
        }
    }

    #[test]
    fn plans_hold_exactly_the_requested_edits() {
        let _serial = crate::serial();
        for generator in [Generator::V1, Generator::V2] {
            let g = generate(generator, "ring", 1_000, 5_000, 20261220, true);
            let t = shortest_path_tree(&g);
            let undirected = generate(generator, "ring", 1_000, 5_000, 20261220, false);
            let sizes = (1..=7).chain(PROFILES.map(|p| p.edits));
            for (edits, cohort) in sizes.flat_map(|n| SSSP_COHORTS.map(|c| (n, c))) {
                for sc in sssp_plan(generator, &g, &t, cohort, 3, edits, 20261220) {
                    let (n, missing) = (sc.edits().count(), sc.missing_edits());
                    assert_eq!((n + missing, sc.requested), (edits, edits), "{cohort}");
                    // gen-v1 drops an edit that its only draw does not find.
                    assert!(missing == 0 || generator == Generator::V1, "{cohort}: {n}");
                }
            }
            for (edits, cohort) in (1..=4).flat_map(|n| CONN_COHORTS.map(|c| (n, c))) {
                for sc in conn_plan(generator, &undirected, cohort, 3, edits, 20261220) {
                    assert_eq!(sc.edits().count(), edits, "{cohort}");
                }
            }
            // The phases of the mixed cohort.
            for (edits, phases) in [
                (1, vec![1]),
                (2, vec![1, 1]),
                (3, vec![1, 1, 1]),
                (4, vec![1, 1, 2]),
                (5, vec![1, 1, 3]),
                (30, vec![10, 10, 10]),
            ] {
                for sc in sssp_plan(generator, &g, &t, "mixed", 3, edits, 20261220) {
                    let sizes: Vec<usize> = sc.commits.iter().map(Vec::len).collect();
                    assert_eq!(sizes, phases, "{edits} edits");
                }
            }
        }
    }

    #[test]
    fn mixed_plans_of_the_profiles_are_reproduced_exactly() {
        let _serial = crate::serial();
        // Fingerprints of the smoke, standard and target sizes, computed before plans of fewer than
        // three edits stopped at the requested number.
        for (generator, digests) in [
            (
                Generator::V1,
                ["743705775472ae23", "24733e6e117a4b0b", "e69da9201661a958"],
            ),
            (
                Generator::V2,
                ["4684c23cf41627c8", "d0baea54cf7cb2b3", "9e9ad19abd4c8674"],
            ),
        ] {
            let g = generate(generator, "ring", 1_000, 5_000, 20261220, true);
            let t = shortest_path_tree(&g);
            for (profile, digest) in PROFILES.iter().zip(digests) {
                let plan = sssp_plan(generator, &g, &t, "mixed", 4, profile.edits, 20261220);
                let plan = [("mixed".to_string(), plan)];
                assert_eq!(plan_digest(&g, &[], &plan), digest, "{}", profile.name);
            }
        }
    }

    #[test]
    fn infeasible_edits_are_reported() {
        let _serial = crate::serial();
        // Weight-one edges cannot be halved: every decrease is infeasible.
        let g = BaseGraph {
            n: 3,
            directed: true,
            source: 0,
            edges: vec![(0, 1, 1), (1, 2, 1)],
        };
        let t = shortest_path_tree(&g);
        for generator in [Generator::V1, Generator::V2] {
            for sc in sssp_plan(generator, &g, &t, "decrease", 2, 4, 1) {
                assert_eq!(
                    (sc.edits().count(), sc.requested, sc.missing_edits()),
                    (0, 4, 4)
                );
            }
        }
    }

    #[test]
    fn plans_are_valid_against_the_base_graph() {
        let _serial = crate::serial();
        let g = generate(Generator::V2, "ring", 400, 2000, 3, true);
        let t = shortest_path_tree(&g);
        for cohort in SSSP_COHORTS {
            for sc in sssp_plan(Generator::V2, &g, &t, cohort, 5, 6, 11) {
                let mut ov = Overlay::new(&g);
                for e in sc.edits() {
                    match *e {
                        Edit::Add(u, v, _) => assert!(ov.weight(u, v).is_none(), "{cohort}"),
                        Edit::Remove(u, v) | Edit::Set(u, v, _) => {
                            assert!(ov.weight(u, v).is_some(), "{cohort}")
                        }
                    }
                    ov.apply(*e);
                }
            }
        }
    }

    #[test]
    fn fingerprints_change_with_any_input() {
        let _serial = crate::serial();
        let g = generate(Generator::V2, "ring", 400, 2000, 3, true);
        let t = shortest_path_tree(&g);
        let plan = vec![(
            "local".to_string(),
            sssp_plan(Generator::V2, &g, &t, "local", 4, 6, 11),
        )];
        let probes = [1, 2, 3];
        let digest = plan_digest(&g, &probes, &plan);
        assert_eq!(digest, plan_digest(&g, &probes, &plan));
        assert_ne!(digest, plan_digest(&g, &[1, 2, 4], &plan));
        let mut other = g.clone();
        other.edges[0].2 += 1;
        assert_ne!(digest, plan_digest(&other, &probes, &plan));
        let mut swapped = plan.clone();
        swapped[0].1.swap(0, 1);
        assert_ne!(digest, plan_digest(&g, &probes, &swapped));
        let sc = &plan[0].1[0];
        let mut reordered = sc.clone();
        reordered.commits[0].reverse();
        assert_ne!(sc.digest(), reordered.digest());
        let mut split = sc.clone();
        let tail = split.commits[0].split_off(1);
        split.commits.push(tail);
        assert_ne!(sc.digest(), split.digest());
        assert_eq!(sc.digest(), sc.clone().digest());
    }

    #[test]
    fn cfg_region_heads_dominate_the_rest_of_their_procedure() {
        let _serial = crate::serial();
        let g = generate(Generator::V2, "cfg", 1_000, 5_000, 20261220, true);
        assert_eq!(g.edges.len(), 5_000);
        let mut graph = chronograph_core::Graph::directed();
        let names: Vec<String> = (0..1_000).map(node_name).collect();
        graph.add_nodes(names.iter().map(String::as_str)).unwrap();
        graph
            .add_edges(
                g.edges
                    .iter()
                    .map(|&(u, v, w)| (names[u as usize].as_str(), names[v as usize].as_str(), w)),
            )
            .unwrap();
        let tree = chronograph_core::Dominators::build(&graph.commit(""), &names[0]).unwrap();
        // Procedure p holds nodes 1 + 128p ..= 128 (p + 1); its region heads every 16 nodes.
        for p in 0..7u32 {
            let start = 1 + 128 * p;
            for head in (start..start + 128).step_by(16) {
                for later in head..start + 128 {
                    let (h, l) = (&names[head as usize], &names[later as usize]);
                    assert!(tree.dominates(h, l).unwrap(), "{h} {l}");
                }
            }
            assert_eq!(
                tree.idom(&names[start as usize]).unwrap().as_deref(),
                Some("v0000000")
            );
        }
    }
}

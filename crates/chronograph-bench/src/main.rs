//! Release-mode benchmark harness for chronograph (one method per process).
//!
//! ```text
//! chronograph-bench run --profile standard --workload ring --method C --family stream --rep 1
//!        [--kind sssp|conn] [--seed N] [--scenarios K] [--retain-limit K] [--verify all|sample|none]
//!        [--cohorts local,delete] [--generator gen-v1|gen-v2]
//! chronograph-bench export --profile smoke --workload ring --kind sssp --out plan.json
//! chronograph-bench indexes --profile standard --workload ring --index scc|triangles|cores|flow|msf|dom
//!        [--rep N] [--seed N] [--scenarios K] [--verify all|none]
//! chronograph-bench storage --profile standard --workload ring [--kind sssp|conn]
//!        [--cohorts local,delete] [--scenarios K] [--edits E] [--seed N]
//! ```
//!
//! Methods: A = conventional independent adjacency copy + fresh Dijkstra/BFS; B = persistent
//! branch + fresh index build; C = persistent branch + incremental `at()` (true rebuilds when
//! unsupported). Families: `stream` (one live scenario at a time) and `retain` (all siblings of
//! a cohort kept alive). Timed blocks contain no printing; every query result is consumed
//! through `black_box`. Verification against an independent oracle runs outside timed blocks.
//! Output: one JSON document on stdout (`schema = chronograph-bench/2`). Schema 2 adds the
//! fingerprints `plan_digest` (graph, probes and every scenario) and per-record
//! `scenario_digest`, so reports can prove that compared records measured identical inputs.
//! `storage` retains the branches of every cohort without an index and breaks the bytes each
//! one adds into trie, adjacency and history allocations (`chronograph-bench-storage/1`).

mod conventional;
mod indexes;
mod memory;
mod rdf;
mod revert;
mod sparql;
mod standing_sparql;
mod storage;
mod workload;

use std::hint::black_box;
use std::time::Instant;

use chronograph_core::{
    Components, ConnectivityOptions, DistanceChange, Graph, ShortestPaths, Snapshot, SsspOptions,
    UpdatePolicy,
};
use serde_json::{Value, json};

use conventional::{Conventional, Oracle, UNREACHABLE};
use workload::{BaseGraph, Edit, Generator, PROFILES, Profile, Rng, Scenario};

#[global_allocator]
static ALLOC: memory::Counting = memory::Counting;

/// Tests in this binary run one at a time: the allocation counters are process-wide.
#[cfg(test)]
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
fn serial() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

const PROBES: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Family {
    Stream,
    Retain,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Sssp,
    Conn,
}

/// Vertices compared with the oracle per scenario. `None` is for unverified pilots and
/// diagnostics only: `scripts/bench_report.py` refuses to report such runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Verify {
    All,
    Sample,
    None,
}

/// Vertex draws (with replacement) per scenario under [`Verify::Sample`].
const SAMPLE_SIZE: usize = 2000;

impl Verify {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "all" => Ok(Verify::All),
            "sample" => Ok(Verify::Sample),
            "none" => Ok(Verify::None),
            other => Err(format!(
                "--verify must be all, sample or none, not {other:?}"
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Verify::All => "all",
            Verify::Sample => "sample",
            Verify::None => "none",
        }
    }
}

struct Args {
    command: String,
    profile: Profile,
    workload: String,
    method: char,
    family: Family,
    kind: Kind,
    rep: u64,
    seed: u64,
    scenarios: Option<usize>,
    retain_limit: Option<usize>,
    verify: Verify,
    cohorts: Option<Vec<String>>,
    out: Option<String>,
    /// Update policy of method C's indexes (shortest paths and connectivity).
    policy: UpdatePolicy,
    /// Index kind of the `indexes` command.
    index: String,
    /// Workload and plan generator version.
    generator: Generator,
    /// Edits per scenario of the `storage` command (the profile's count if absent).
    edits: Option<usize>,
}

/// The commands with the flags that each of them reads. Any other flag is an error: a campaign must
/// not run with a setting that it ignores.
const COMMANDS: [(&str, &str); 4] = [
    (
        "run",
        "--profile --workload --method --family --kind --rep --seed --scenarios --retain-limit \
         --verify --cohorts --policy --generator --out",
    ),
    (
        "export",
        "--profile --workload --kind --cohorts --scenarios --seed --generator --out",
    ),
    (
        "indexes",
        "--profile --workload --index --rep --seed --scenarios --verify --generator --out",
    ),
    (
        "storage",
        "--profile --workload --kind --cohorts --scenarios --edits --seed --generator --out",
    ),
];

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Sssp => "sssp",
            Kind::Conn => "conn",
        }
    }

    /// The cohorts that plans of this kind can have.
    fn cohorts(self) -> &'static [&'static str] {
        match self {
            Kind::Sssp => &workload::SSSP_COHORTS,
            Kind::Conn => &workload::CONN_COHORTS,
        }
    }
}

/// A count of what is measured, which must be at least 1.
fn positive(flag: &str, value: &str) -> Result<usize, String> {
    match value.parse() {
        Ok(0) => Err(format!("{flag} must be at least 1")),
        Ok(n) => Ok(n),
        Err(e) => Err(format!("{flag}: {e}")),
    }
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut it = args.into_iter();
    let command = it
        .next()
        .ok_or("missing command (run | export | indexes | storage)")?;
    let &(_, flags) = COMMANDS
        .iter()
        .find(|(name, _)| *name == command)
        .ok_or(format!("unknown command {command}"))?;
    let mut a = Args {
        command,
        profile: PROFILES[0],
        workload: "ring".into(),
        method: 'C',
        family: Family::Stream,
        kind: Kind::Sssp,
        rep: 0,
        seed: 20261220,
        scenarios: None,
        retain_limit: None,
        verify: Verify::All,
        cohorts: None,
        out: None,
        policy: UpdatePolicy::Conservative,
        index: "scc".into(),
        generator: Generator::V2,
        edits: None,
    };
    while let Some(flag) = it.next() {
        let reads = |flags: &str| flags.split(' ').any(|f| f == flag);
        if !reads(flags) {
            return Err(if COMMANDS.iter().any(|(_, flags)| reads(flags)) {
                format!("{} does not read {flag}", a.command)
            } else {
                format!("unknown flag {flag}")
            });
        }
        let val = it.next().ok_or(format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--profile" => {
                a.profile = *PROFILES
                    .iter()
                    .find(|p| p.name == val)
                    .ok_or(format!("unknown profile {val}"))?
            }
            "--workload" => {
                if !workload::WORKLOADS.contains(&val.as_str()) {
                    return Err(format!("unknown workload {val}"));
                }
                a.workload = val
            }
            "--method" => {
                a.method = match val.as_str() {
                    "A" => 'A',
                    "B" => 'B',
                    "C" => 'C',
                    _ => return Err(format!("method must be A, B or C, not {val:?}")),
                }
            }
            "--family" => {
                a.family = match val.as_str() {
                    "stream" => Family::Stream,
                    "retain" => Family::Retain,
                    _ => return Err("family must be stream or retain".into()),
                }
            }
            "--kind" => {
                a.kind = match val.as_str() {
                    "sssp" => Kind::Sssp,
                    "conn" => Kind::Conn,
                    _ => return Err("kind must be sssp or conn".into()),
                }
            }
            "--rep" => a.rep = val.parse().map_err(|e| format!("--rep: {e}"))?,
            "--seed" => a.seed = val.parse().map_err(|e| format!("--seed: {e}"))?,
            "--scenarios" => a.scenarios = Some(positive(&flag, &val)?),
            "--retain-limit" => a.retain_limit = Some(positive(&flag, &val)?),
            "--verify" => a.verify = Verify::parse(&val)?,
            "--cohorts" => a.cohorts = Some(val.split(',').map(str::to_string).collect()),
            "--out" => a.out = Some(val),
            "--index" => {
                if !indexes::INDEXES.contains(&val.as_str()) {
                    return Err(format!("unknown index {val}"));
                }
                a.index = val
            }
            "--policy" => {
                a.policy = match val.as_str() {
                    "conservative" => UpdatePolicy::Conservative,
                    "dynamic" => UpdatePolicy::Dynamic,
                    _ => return Err("policy must be conservative or dynamic".into()),
                }
            }
            "--generator" => a.generator = Generator::parse(&val)?,
            // The other commands' plans keep the profile's edit count, which reports compare.
            "--edits" => a.edits = Some(positive(&flag, &val)?),
            other => unreachable!("{other} is a flag of {}", a.command),
        }
    }
    if a.command == "indexes" && a.verify == Verify::Sample {
        // Every incremental index result is compared with a fresh build as a whole.
        return Err("indexes: --verify must be all or none".into());
    }
    if a.retain_limit.is_some() && a.family != Family::Retain {
        return Err("--retain-limit applies to --family retain only".into());
    }
    if let Some(chosen) = &a.cohorts {
        let known = a.kind.cohorts();
        let mut distinct = chosen.clone();
        distinct.sort_unstable();
        distinct.dedup();
        if distinct.len() != chosen.len() || !chosen.iter().all(|c| known.contains(&c.as_str())) {
            return Err(format!(
                "--cohorts of --kind {} must be distinct names among {}, not {:?}",
                a.kind.as_str(),
                known.join(","),
                chosen.join(",")
            ));
        }
    }
    Ok(a)
}

fn ns(t: Instant) -> u64 {
    t.elapsed().as_nanos() as u64
}

/// The median of `xs`, which for an even number of them is the mean of the two in the middle.
fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(f64::total_cmp);
    (xs[(xs.len() - 1) / 2] + xs[xs.len() / 2]) / 2.0
}

/// Names for the base graph and pre-resolved edit names (generated outside timed blocks).
struct Named {
    nodes: Vec<String>,
}

impl Named {
    fn new(n: usize) -> Self {
        Named {
            nodes: (0..n as u32).map(workload::node_name).collect(),
        }
    }

    fn of(&self, i: u32) -> &str {
        &self.nodes[i as usize]
    }
}

fn apply_lib(g: &mut Graph, names: &Named, e: &Edit) {
    let r = match *e {
        Edit::Add(u, v, w) => g.add_edge(names.of(u), names.of(v), w),
        Edit::Remove(u, v) => g.remove_edge(names.of(u), names.of(v)),
        Edit::Set(u, v, w) => g.set_weight(names.of(u), names.of(v), w),
    };
    r.expect("generated edits are valid");
}

fn probes(n: usize, seed: u64) -> Vec<u32> {
    let mut rng = Rng::new(seed, 77, 0);
    (0..PROBES).map(|_| rng.below(n as u64) as u32).collect()
}

fn verify_indices(n: usize, mode: Verify, seed: u64, scenario: usize) -> Vec<u32> {
    match mode {
        Verify::All => (0..n as u32).collect(),
        Verify::Sample => {
            let mut rng = Rng::new(seed, 555, scenario as u64);
            (0..SAMPLE_SIZE.min(n))
                .map(|_| rng.below(n as u64) as u32)
                .collect()
        }
        Verify::None => Vec::new(),
    }
}

/// Setup shared by all methods for one process.
struct Setup {
    graph: BaseGraph,
    oracle: Oracle,
    names: Named,
    probes: Vec<u32>,
    /// Canonical component label (smallest member index) of every vertex of the base version,
    /// from the oracle (connectivity only): what the connectivity materialization compares with.
    base_components: Vec<u32>,
}

/// The output of the timed materialization phase, the same observable result for every method:
/// the vertices whose shortest-path distance, or whose canonical component label (smallest member
/// index), differs from the base version, with the base and the scenario value, in vertex order
/// (`None` = unreachable). It is compared with the oracle and dropped outside the timed blocks.
#[derive(Debug, PartialEq)]
enum Materialized {
    /// Method A's distance changes.
    Distances(Vec<(u32, Option<u64>, Option<u64>)>),
    /// `ShortestPaths::diff` of the base and the scenario index (by node ID, `u128` costs).
    PathDiff(Vec<DistanceChange>),
    /// Component label changes (every method).
    Components(Vec<(u32, u32, u32)>),
}

impl Materialized {
    fn len(&self) -> usize {
        match self {
            Materialized::Distances(v) => v.len(),
            Materialized::PathDiff(v) => v.len(),
            Materialized::Components(v) => v.len(),
        }
    }

    /// The changes in method A's representation, for comparison with the oracle.
    fn normalized(self) -> Materialized {
        match self {
            Materialized::PathDiff(v) => Materialized::Distances(
                v.into_iter()
                    .map(|(node, old, new)| {
                        let to_u64 = |d: Option<u128>| {
                            d.map(|d| u64::try_from(d).unwrap_or(UNREACHABLE - 1))
                        };
                        (node_index(&node), to_u64(old), to_u64(new))
                    })
                    .collect(),
            ),
            other => other,
        }
    }
}

/// Index of a generated node ID (`v` followed by the zero-padded index; every profile has at
/// most 10^7 vertices, so ID order is index order).
fn node_index(name: &str) -> u32 {
    name[1..].parse().expect("generated node IDs")
}

/// Canonical label changes from per-vertex labels (each the smallest index of its component).
fn label_changes(base: &[u32], labels: impl Iterator<Item = (u32, u32)>) -> Vec<(u32, u32, u32)> {
    let mut out: Vec<(u32, u32, u32)> = labels
        .filter(|&(v, label)| base[v as usize] != label)
        .map(|(v, label)| (v, base[v as usize], label))
        .collect();
    out.sort_unstable();
    out
}

enum Base {
    A {
        conv: Conventional,
        dist: Vec<u64>,
        labels: Vec<u32>,
    },
    Lib {
        snap: Snapshot,
        paths: Option<ShortestPaths>,
        comps: Option<Components>,
    },
}

fn build_base(a: &Args, s: &Setup) -> (Base, Value) {
    let g = &s.graph;
    let live0 = memory::live();
    match a.method {
        'A' => {
            let t = Instant::now();
            let conv = Conventional::from_base(g);
            let ingest = ns(t);
            let t = Instant::now();
            let (dist, labels) = match a.kind {
                Kind::Sssp => (conv.dijkstra(g.source), Vec::new()),
                Kind::Conn => (Vec::new(), conv.components().0),
            };
            let first = ns(t);
            let setup = json!({"ingest_ns": ingest, "first_index_ns": first, "base_live_bytes": memory::live().saturating_sub(live0)});
            (Base::A { conv, dist, labels }, setup)
        }
        _ => {
            let edges: Vec<(&str, &str, u64)> = g
                .edges
                .iter()
                .map(|&(u, v, w)| (s.names.of(u), s.names.of(v), w))
                .collect();
            let t = Instant::now();
            let mut graph = Graph::new(g.directed);
            graph.add_nodes(&s.names.nodes).expect("unique names");
            let nodes_ns = ns(t);
            let t = Instant::now();
            graph.add_edges(edges).expect("unique edges");
            let edges_ns = ns(t);
            let t = Instant::now();
            let snap = graph.commit("base");
            let commit_ns = ns(t);
            drop(graph);
            let t = Instant::now();
            let (paths, comps) = match a.kind {
                Kind::Sssp => (
                    Some(
                        ShortestPaths::build_with(
                            &snap,
                            s.names.of(g.source),
                            SsspOptions::new().with_policy(a.policy),
                        )
                        .unwrap(),
                    ),
                    None,
                ),
                Kind::Conn => (
                    None,
                    Some(
                        Components::build_with(
                            &snap,
                            ConnectivityOptions::new().with_policy(a.policy),
                        )
                        .unwrap(),
                    ),
                ),
            };
            let first = ns(t);
            let setup = json!({
                "ingest_ns": nodes_ns + edges_ns + commit_ns,
                "ingest_nodes_ns": nodes_ns, "ingest_edges_ns": edges_ns, "ingest_commit_ns": commit_ns,
                "first_index_ns": first,
                "base_live_bytes": memory::live().saturating_sub(live0),
            });
            (Base::Lib { snap, paths, comps }, setup)
        }
    }
}

/// Live result of one scenario (kept for the retain family).
enum Live {
    /// The adjacency copy is held only so retained-memory measurements include it.
    A {
        _adjacency: Conventional,
        dist: Vec<u64>,
        labels: Vec<u32>,
    },
    Lib(Snapshot, Option<ShortestPaths>, Option<Components>),
}

struct Outcome {
    live: Live,
    record: serde_json::Map<String, Value>,
    materialized: Materialized,
}

fn run_scenario(a: &Args, s: &Setup, base: &Base, sc: &Scenario) -> Outcome {
    let mut rec = serde_json::Map::new();
    let source = s.graph.source;
    let (branch_ns, edit_ns, commit_ns, index_ns, probe_ns, mat_ns, live, materialized);
    match base {
        Base::A {
            conv,
            dist: base_dist,
            labels: base_labels,
        } => {
            let t = Instant::now();
            let mut c = conv.clone();
            branch_ns = ns(t);
            let t = Instant::now();
            for e in sc.edits() {
                c.apply(e);
            }
            edit_ns = ns(t);
            commit_ns = 0;
            let t = Instant::now();
            let (dist, labels) = match a.kind {
                Kind::Sssp => (c.dijkstra(source), Vec::new()),
                Kind::Conn => (Vec::new(), c.components().0),
            };
            index_ns = ns(t);
            let t = Instant::now();
            let mut acc = 0u64;
            for (i, &p) in s.probes.iter().enumerate() {
                acc = acc.wrapping_add(match a.kind {
                    Kind::Sssp => dist[p as usize],
                    Kind::Conn => {
                        let q = s.probes[(i + 1) % PROBES];
                        (labels[p as usize] == labels[q as usize]) as u64
                    }
                });
            }
            black_box(acc);
            probe_ns = ns(t);
            let t = Instant::now();
            let reach = |d: u64| (d != UNREACHABLE).then_some(d);
            materialized = match a.kind {
                Kind::Sssp => Materialized::Distances(
                    dist.iter()
                        .zip(base_dist)
                        .enumerate()
                        .filter(|(_, (x, y))| x != y)
                        .map(|(v, (&x, &y))| (v as u32, reach(y), reach(x)))
                        .collect(),
                ),
                // BFS labels are canonical: every component is labelled by its smallest index.
                Kind::Conn => Materialized::Components(label_changes(
                    base_labels,
                    labels.iter().enumerate().map(|(v, &l)| (v as u32, l)),
                )),
            };
            black_box(materialized.len());
            mat_ns = ns(t);
            live = Live::A {
                _adjacency: c,
                dist,
                labels,
            };
        }
        Base::Lib {
            snap: base_snap,
            paths: base_paths,
            comps: base_comps,
        } => {
            let t = Instant::now();
            let mut g = base_snap.branch();
            branch_ns = ns(t);
            let (mut e_ns, mut c_ns) = (0u64, 0u64);
            let mut snap = None;
            for commit in &sc.commits {
                let t = Instant::now();
                for e in commit {
                    apply_lib(&mut g, &s.names, e);
                }
                e_ns += ns(t);
                let t = Instant::now();
                snap = Some(g.commit(""));
                c_ns += ns(t);
            }
            edit_ns = e_ns;
            commit_ns = c_ns;
            let snap = snap.unwrap_or_else(|| g.commit(""));
            drop(g);
            let t = Instant::now();
            let (paths, comps) = match (a.kind, a.method) {
                (Kind::Sssp, 'B') => (
                    Some(ShortestPaths::build(&snap, s.names.of(source)).unwrap()),
                    None,
                ),
                (Kind::Sssp, _) => (Some(base_paths.as_ref().unwrap().at(&snap).unwrap()), None),
                (Kind::Conn, 'B') => (None, Some(Components::build(&snap).unwrap())),
                (Kind::Conn, _) => (None, Some(base_comps.as_ref().unwrap().at(&snap).unwrap())),
            };
            index_ns = ns(t);
            let t = Instant::now();
            let mut acc = 0u128;
            for (i, &p) in s.probes.iter().enumerate() {
                acc = acc.wrapping_add(match (&paths, &comps) {
                    (Some(pp), _) => pp.distance_to(s.names.of(p)).unwrap().unwrap_or(u128::MAX),
                    (_, Some(cc)) => cc
                        .connected(s.names.of(p), s.names.of(s.probes[(i + 1) % PROBES]))
                        .unwrap() as u128,
                    _ => unreachable!(),
                });
            }
            black_box(acc);
            probe_ns = ns(t);
            let t = Instant::now();
            materialized = match (&paths, &comps) {
                (Some(pp), _) => {
                    Materialized::PathDiff(base_paths.as_ref().unwrap().diff(pp).unwrap())
                }
                // Components are sorted and ordered by their smallest ID, which is the canonical
                // label of every member (IDs order like their indices).
                (_, Some(cc)) => Materialized::Components(label_changes(
                    &s.base_components,
                    cc.components().iter().flat_map(|members| {
                        let label = node_index(&members[0]);
                        members.iter().map(move |m| (node_index(m), label))
                    }),
                )),
                _ => unreachable!(),
            };
            black_box(materialized.len());
            mat_ns = ns(t);
            if let Some(pp) = &paths {
                let st = pp.stats();
                rec.insert("mode".into(), json!(st.mode.as_str()));
                rec.insert("reason".into(), json!(st.reason));
                rec.insert("version_steps".into(), json!(st.version_steps));
                rec.insert("changed_labels".into(), json!(st.changed_labels));
                rec.insert("scanned_edges".into(), json!(st.scanned_edges));
                rec.insert("heap_pushes".into(), json!(st.heap_pushes));
                rec.insert("heap_pops".into(), json!(st.heap_pops));
                rec.insert("copied_blocks".into(), json!(st.copied_blocks));
                rec.insert("invalidated_labels".into(), json!(st.invalidated_labels));
                rec.insert("densified".into(), json!(st.densified));
            }
            if let Some(cc) = &comps {
                let st = cc.stats();
                rec.insert("mode".into(), json!(st.mode.as_str()));
                rec.insert("reason".into(), json!(st.reason));
                rec.insert("unions".into(), json!(st.unions));
                rec.insert("scanned_edges".into(), json!(st.scanned_edges));
                rec.insert("copied_blocks".into(), json!(st.copied_blocks));
            }
            live = Live::Lib(snap, paths, comps);
        }
    }
    for (k, v) in [
        ("branch_ns", branch_ns),
        ("edit_ns", edit_ns),
        ("commit_ns", commit_ns),
        ("index_ns", index_ns),
        ("probe_ns", probe_ns),
        ("materialize_ns", mat_ns),
        (
            "branch_to_probe_ns",
            branch_ns + edit_ns + commit_ns + index_ns + probe_ns,
        ),
    ] {
        rec.insert(k.into(), json!(v));
    }
    rec.insert("edits".into(), json!(sc.edits().count()));
    rec.insert("commits".into(), json!(sc.commits.len()));
    rec.insert("materialized_changes".into(), json!(materialized.len()));
    Outcome {
        live,
        record: rec,
        materialized,
    }
}

/// Compares a scenario result and its materialized changes with the oracle (outside timed
/// blocks); any difference counts as a mismatch.
#[allow(clippy::too_many_arguments)]
fn verify(
    a: &Args,
    s: &Setup,
    sc: &Scenario,
    idx: usize,
    live: &Live,
    base_oracle: &[u64],
    materialized: Materialized,
    rec: &mut serde_json::Map<String, Value>,
) {
    let check = verify_indices(s.graph.n, a.verify, a.seed, idx);
    let mut mismatches = 0u64;
    let full = a.verify != Verify::None;
    match a.kind {
        Kind::Sssp => {
            let expect = s.oracle.distances(sc, s.graph.source);
            let improved = expect
                .iter()
                .zip(base_oracle)
                .filter(|(x, y)| x < y)
                .count();
            let changed = expect
                .iter()
                .zip(base_oracle)
                .filter(|(x, y)| x != y)
                .count();
            rec.insert("improved".into(), json!(improved));
            rec.insert("changed".into(), json!(changed));
            rec.insert(
                "affected_fraction".into(),
                json!(changed as f64 / s.graph.n as f64),
            );
            for &i in &check {
                let want = expect[i as usize];
                let got = match live {
                    Live::A { dist, .. } => dist[i as usize],
                    Live::Lib(_, Some(p), _) => match p.distance_to(s.names.of(i)).unwrap() {
                        Some(d) => u64::try_from(d).unwrap_or(UNREACHABLE - 1),
                        None => UNREACHABLE,
                    },
                    _ => unreachable!(),
                };
                mismatches += (got != want) as u64;
            }
            if full {
                let reach = |d: u64| (d != UNREACHABLE).then_some(d);
                let want: Vec<_> = expect
                    .iter()
                    .zip(base_oracle)
                    .enumerate()
                    .filter(|(_, (x, y))| x != y)
                    .map(|(v, (&x, &y))| (v as u32, reach(y), reach(x)))
                    .collect();
                match materialized.normalized() {
                    Materialized::Distances(got) => mismatches += (got != want) as u64,
                    _ => unreachable!(),
                }
            }
        }
        Kind::Conn => {
            let (reps, count) = s.oracle.components(sc);
            match live {
                Live::A { labels, .. } => {
                    mismatches += check
                        .iter()
                        .filter(|&&i| labels[i as usize] != reps[i as usize])
                        .count() as u64;
                }
                Live::Lib(_, _, Some(c)) => {
                    mismatches += (c.component_count() != count) as u64;
                    for &i in &check {
                        mismatches += (!c
                            .connected(s.names.of(i), s.names.of(reps[i as usize]))
                            .unwrap()) as u64;
                    }
                }
                _ => unreachable!(),
            }
            if full {
                let want = label_changes(
                    &s.base_components,
                    reps.iter().enumerate().map(|(v, &r)| (v as u32, r)),
                );
                match materialized {
                    Materialized::Components(got) => mismatches += (got != want) as u64,
                    _ => unreachable!(),
                }
            }
            rec.insert("components".into(), json!(count));
        }
    }
    rec.insert("verified_vertices".into(), json!(check.len()));
    rec.insert("materialized_verified".into(), json!(full));
    rec.insert("mismatches".into(), json!(mismatches));
}

fn sharing(base: &Base, live: &Live) -> Value {
    match (base, live) {
        (Base::Lib { snap, paths, .. }, Live::Lib(s, p, _)) => {
            let st = s.storage_sharing(snap);
            let labels = match (p, paths) {
                (Some(p), Some(bp)) => {
                    let r = p.label_sharing(bp);
                    json!({"leaves": r.leaves, "shared_leaves": r.shared_leaves})
                }
                _ => Value::Null,
            };
            json!({
                "graph_leaves": st.leaves, "graph_shared_leaves": st.shared_leaves,
                "buckets": st.buckets, "shared_buckets": st.shared_buckets, "labels": labels,
            })
        }
        _ => Value::Null,
    }
}

/// Memory accounting of one cohort after its scenarios ran. `kept` holds the retained siblings
/// (empty for the stream family) and `bookkeeping` the harness's records and samples, which stay
/// live throughout: the retained state is what dropping only the siblings frees, so record sizes
/// never enter `bytes_per_retained_sibling`. The handle vector's buffer, the bookkeeping (size of
/// a copy) and whatever else stays allocated after the drop are reported separately.
fn cohort_memory<T>(
    live_before: usize,
    peak: usize,
    kept: Vec<T>,
    bookkeeping: &[&[Value]],
) -> Value {
    let retained = kept.len();
    let live_retained = memory::live();
    let mut kept = kept;
    let t = Instant::now();
    kept.clear(); // the sibling states only; the vector keeps its buffer
    let drop_all_ns = ns(t);
    let live_released = memory::live();
    drop(kept);
    let live_after = memory::live();
    let state = live_retained.saturating_sub(live_released);
    let harness: usize = bookkeeping
        .iter()
        .map(|items| memory::size_of_copy(items))
        .sum();
    let left = live_after as i64 - live_before as i64;
    json!({
        "live_before": live_before,
        "peak_during": peak,
        "peak_delta": peak - live_before,
        "retained": retained,
        "live_with_retained": live_retained,
        "live_after_release": live_released,
        "retained_state_bytes": state,
        "bytes_per_retained_sibling": if retained > 0 { state as f64 / retained as f64 } else { 0.0 },
        "handle_vector_bytes": live_released.saturating_sub(live_after),
        "drop_all_ns": drop_all_ns,
        "live_after_drop": live_after,
        "leaked_after_drop": left,
        "harness_record_bytes": harness,
        "residual_after_drop": left - harness as i64,
    })
}

fn run(a: &Args) -> Value {
    let p = a.profile;
    let directed = a.kind == Kind::Sssp;
    let t = Instant::now();
    let graph = workload::generate(
        a.generator,
        &a.workload,
        p.vertices,
        p.edges,
        a.seed,
        directed,
    );
    let tree = workload::shortest_path_tree(&graph);
    let siblings = a.scenarios.unwrap_or(p.siblings);
    let cohort_names: Vec<String> = a
        .cohorts
        .clone()
        .unwrap_or_else(|| a.kind.cohorts().iter().map(|c| c.to_string()).collect());
    let plans: Vec<(String, Vec<Scenario>)> = cohort_names
        .iter()
        .map(|c| {
            let plan = match a.kind {
                Kind::Sssp => {
                    workload::sssp_plan(a.generator, &graph, &tree, c, siblings, p.edits, a.seed)
                }
                Kind::Conn => {
                    workload::conn_plan(a.generator, &graph, c, siblings, p.edits, a.seed)
                }
            };
            (c.clone(), plan)
        })
        .collect();
    let reachable = tree.dist.iter().filter(|d| d.is_some()).count();
    let mut setup_data = Setup {
        oracle: Oracle::new(&graph),
        names: Named::new(graph.n),
        probes: probes(graph.n, a.seed),
        base_components: Vec::new(),
        graph,
    };
    let generation_ns = ns(t);
    if a.kind == Kind::Conn {
        setup_data.base_components = setup_data.oracle.components(&Scenario::default()).0;
    }
    let plan_digest = workload::plan_digest(&setup_data.graph, &setup_data.probes, &plans);
    let base_oracle = match a.kind {
        Kind::Sssp => setup_data
            .oracle
            .distances(&Scenario::default(), setup_data.graph.source),
        Kind::Conn => Vec::new(),
    };
    let live_before_setup = memory::live();
    let (base, setup) = build_base(a, &setup_data);
    let live_after_setup = memory::live();
    let mut cohorts = Vec::new();
    let retain_cap = a.retain_limit.unwrap_or(usize::MAX);
    for (name, plan) in &plans {
        let mut records = Vec::new();
        let live_before = memory::live();
        memory::reset_peak();
        let mut kept: Vec<Live> = Vec::new();
        let mut sharing_samples = Vec::new();
        for (i, sc) in plan.iter().enumerate() {
            if a.family == Family::Retain && i >= retain_cap {
                break;
            }
            let Outcome {
                live,
                mut record,
                materialized,
            } = run_scenario(a, &setup_data, &base, sc);
            verify(
                a,
                &setup_data,
                sc,
                i,
                &live,
                &base_oracle,
                materialized,
                &mut record,
            );
            record.insert("scenario_digest".into(), json!(sc.digest()));
            record.insert("edits_requested".into(), json!(sc.requested));
            // Requested edits the generator found no candidate for (infeasible under gen-v2).
            record.insert("edits_missing".into(), json!(sc.missing_edits()));
            match a.family {
                Family::Stream => {
                    let t = Instant::now();
                    drop(live);
                    record.insert("drop_ns".into(), json!(ns(t)));
                }
                Family::Retain => {
                    if sharing_samples.len() < 3 {
                        sharing_samples.push(sharing(&base, &live));
                    }
                    kept.push(live);
                }
            }
            records.push(Value::Object(record));
        }
        let peak = memory::peak();
        let memory = cohort_memory(
            live_before,
            peak,
            kept,
            &[records.as_slice(), sharing_samples.as_slice()],
        );
        cohorts.push(json!({
            "cohort": name,
            "scenarios": records.len(),
            "records": records,
            "memory": memory,
            "sharing_samples": sharing_samples,
        }));
    }
    json!({
        "schema": "chronograph-bench/2",
        "generator": a.generator.as_str(),
        "chronograph_core": chronograph_core::VERSION,
        "profile": p.name,
        "workload": a.workload,
        "kind": a.kind.as_str(),
        "method": a.method.to_string(),
        "policy": a.policy.as_str(),
        "family": match a.family { Family::Stream => "stream", Family::Retain => "retain" },
        "rep": a.rep,
        "seed": a.seed,
        "verify": a.verify.as_str(),
        "plan_digest": plan_digest,
        "graph": {
            "vertices": setup_data.graph.n,
            "edges": setup_data.graph.edges.len(),
            "directed": setup_data.graph.directed,
            "reachable_from_source": reachable,
            "edits_per_scenario": p.edits,
            "siblings": siblings,
            "profile_siblings": p.siblings,
            "requested_edges": p.edges,
        },
        "generation_ns": generation_ns,
        "setup": setup,
        "memory": {
            "live_before_setup": live_before_setup,
            "live_after_setup": live_after_setup,
            "process_live_peak": memory::process_peak(),
        },
        "cohorts": cohorts,
        "unit_note": "times in nanoseconds; memory in bytes requested from the allocator (excludes allocator overhead)",
    })
}

/// Writes the workload and plans as JSON (indices; node i is named `v` + 7-digit index).
fn export(a: &Args) -> Value {
    let p = a.profile;
    let directed = a.kind == Kind::Sssp;
    let graph = workload::generate(
        a.generator,
        &a.workload,
        p.vertices,
        p.edges,
        a.seed,
        directed,
    );
    let tree = workload::shortest_path_tree(&graph);
    let siblings = a.scenarios.unwrap_or(p.siblings);
    let default: &[&str] = match a.kind {
        Kind::Sssp => &["local", "delete"],
        Kind::Conn => a.kind.cohorts(),
    };
    let cohorts: Vec<String> = a
        .cohorts
        .clone()
        .unwrap_or_else(|| default.iter().map(|c| c.to_string()).collect());
    let edit = |e: &Edit| match *e {
        Edit::Add(u, v, w) => json!(["add", u, v, w]),
        Edit::Remove(u, v) => json!(["remove", u, v, 0]),
        Edit::Set(u, v, w) => json!(["set", u, v, w]),
    };
    let mut plans = serde_json::Map::new();
    for c in &cohorts {
        let plan = match a.kind {
            Kind::Sssp => {
                workload::sssp_plan(a.generator, &graph, &tree, c, siblings, p.edits, a.seed)
            }
            Kind::Conn => workload::conn_plan(a.generator, &graph, c, siblings, p.edits, a.seed),
        };
        let scenarios: Vec<Value> = plan
            .iter()
            .map(|sc| {
                json!(
                    sc.commits
                        .iter()
                        .map(|cm| cm.iter().map(edit).collect::<Vec<_>>())
                        .collect::<Vec<_>>()
                )
            })
            .collect();
        plans.insert(c.clone(), json!(scenarios));
    }
    json!({
        "schema": "chronograph-bench-plan/1",
        "generator": a.generator.as_str(),
        "profile": p.name, "workload": a.workload, "seed": a.seed, "directed": directed,
        "vertices": graph.n, "source": graph.source,
        "edges": graph.edges.iter().map(|&(u, v, w)| json!([u, v, w])).collect::<Vec<_>>(),
        "probes": probes(graph.n, a.seed),
        "cohorts": plans,
    })
}

fn main() {
    // The RDF, SPARQL and revert benchmarks have their own flags.
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let own: Option<fn(Vec<String>) -> _> = match raw.first().map(String::as_str) {
        Some("rdf") => Some(rdf::main),
        Some("sparql") => Some(sparql::main),
        Some("standing-sparql") => Some(standing_sparql::main),
        Some("revert") => Some(revert::main),
        _ => None,
    };
    if let Some(run) = own {
        match run(raw[1..].to_vec()) {
            Ok((doc, Some(path))) => std::fs::write(path, doc.to_string()).expect("write output"),
            Ok((doc, None)) => println!("{doc}"),
            Err(e) => {
                eprintln!("error: {e}\n{}", include_str!("usage.txt"));
                std::process::exit(2);
            }
        }
        return;
    }
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n{}", include_str!("usage.txt"));
            std::process::exit(2);
        }
    };
    let doc = match args.command.as_str() {
        "run" => run(&args),
        "export" => export(&args),
        "indexes" => indexes::run(
            args.generator,
            args.profile,
            &args.workload,
            &args.index,
            args.rep,
            args.seed,
            args.scenarios,
            args.verify == Verify::All,
        ),
        "storage" => storage::run(
            args.generator,
            args.profile,
            &args.workload,
            args.kind == Kind::Sssp,
            args.cohorts.clone(),
            args.scenarios,
            args.edits,
            args.seed,
        ),
        other => unreachable!("{other} is a command"),
    };
    let text = doc.to_string();
    match &args.out {
        Some(path) => std::fs::write(path, text).expect("write output"),
        None => println!("{text}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args, String> {
        parse_args(list.iter().map(|s| s.to_string()))
    }

    #[test]
    fn the_median_of_an_even_number_of_times_is_between_two() {
        assert_eq!(median(vec![9.0, 1.0, 4.0]), 4.0);
        assert_eq!(median(vec![9.0, 1.0, 4.0, 2.0]), 3.0);
        assert_eq!(median(vec![7.0]), 7.0);
    }

    #[test]
    fn verification_modes_are_validated() {
        let _serial = serial();
        for (value, mode) in [
            ("all", Verify::All),
            ("sample", Verify::Sample),
            ("none", Verify::None),
        ] {
            let a = args(&["run", "--verify", value]).unwrap();
            assert_eq!((a.verify, a.verify.as_str()), (mode, value));
        }
        for typo in ["al", "", "ALL", "sampled"] {
            assert!(args(&["run", "--verify", typo]).is_err(), "{typo:?}");
        }
        assert!(args(&["indexes", "--verify", "sample"]).is_err());
        assert_eq!(args(&["run"]).unwrap().verify, Verify::All);
        assert_eq!(args(&["run"]).unwrap().generator, Generator::V2);
        let v1 = args(&["run", "--generator", "gen-v1"]).unwrap().generator;
        assert_eq!(v1.as_str(), "gen-v1/splitmix64");
        assert!(args(&["run", "--generator", "gen-v3"]).is_err());
    }

    #[test]
    fn settings_that_measure_nothing_or_something_else_are_refused() {
        let _serial = serial();
        for (list, reason) in [
            (&["run", "--scenarios", "0"][..], "at least 1"),
            (&["indexes", "--scenarios", "0"], "at least 1"),
            (&["export", "--scenarios", "0"], "at least 1"),
            (&["storage", "--scenarios", "0"], "at least 1"),
            (&["run", "--scenarios", "-1"], "--scenarios"),
            (
                &["run", "--family", "retain", "--retain-limit", "0"],
                "at least 1",
            ),
            (&["run", "--retain-limit", "5"], "--family retain only"),
            (&["run", "--method", "BROKEN"], "A, B or C"),
            (&["run", "--method", "a"], "A, B or C"),
            (&["run", "--method", ""], "A, B or C"),
            (&["run", "--cohorts", "insert"], "nonimproving,local"),
            (&["run", "--cohorts", ""], "distinct names"),
            (&["run", "--cohorts", "local,"], "distinct names"),
            (&["run", "--cohorts", "local,local"], "distinct names"),
            (
                &["run", "--kind", "conn", "--cohorts", "local"],
                "insert,delete",
            ),
            // The kind may follow the cohorts.
            (
                &["storage", "--cohorts", "mixed", "--kind", "conn"],
                "insert,delete",
            ),
            (&["indexes", "--cohorts", "delete"], "does not read"),
            (&["indexes", "--method", "B"], "does not read"),
            (&["export", "--method", "A"], "does not read"),
            (&["storage", "--index", "scc"], "does not read"),
            (&["run", "--edits", "5"], "does not read"),
            (&["storage", "--edits", "0"], "at least 1"),
            (&["run", "--cohort", "local"], "unknown flag"),
            (&["run", "--seed"], "missing value"),
            (&["index"], "unknown command"),
            (&[], "missing command"),
        ] {
            let error = args(list).err().unwrap_or_default();
            assert!(error.contains(reason), "{list:?}: {error:?}");
        }
        let a = args(&["run", "--cohorts", "delete,insert", "--kind", "conn"]).unwrap();
        assert_eq!(a.cohorts.unwrap(), ["delete", "insert"]);
        let a = args(&["run", "--family", "retain", "--retain-limit", "1"]).unwrap();
        assert_eq!(a.retain_limit, Some(1));
    }

    #[test]
    fn verified_vertices_follow_the_mode() {
        let _serial = serial();
        assert_eq!(verify_indices(500, Verify::All, 1, 0).len(), 500);
        assert_eq!(verify_indices(500, Verify::Sample, 1, 0).len(), 500);
        let sample = verify_indices(50_000, Verify::Sample, 1, 3);
        assert_eq!(sample.len(), SAMPLE_SIZE);
        assert!(sample.iter().all(|&i| i < 50_000));
        assert_eq!(sample, verify_indices(50_000, Verify::Sample, 1, 3));
        assert!(verify_indices(500, Verify::None, 1, 0).is_empty());
    }

    fn smoke_run(extra: &[&str]) -> Value {
        let mut list = vec!["run", "--profile", "smoke", "--scenarios", "2"];
        list.extend_from_slice(extra);
        run(&args(&list).unwrap())
    }

    #[test]
    fn storage_footprints_explain_the_retained_bytes() {
        let _serial = serial();
        for kind in ["sssp", "conn"] {
            let list = [
                "storage",
                "--profile",
                "smoke",
                "--workload",
                "hub",
                "--kind",
                kind,
                "--scenarios",
                "4",
                "--edits",
                "8",
            ];
            let a = args(&list).unwrap();
            let doc = storage::run(
                a.generator,
                a.profile,
                &a.workload,
                a.kind == Kind::Sssp,
                a.cohorts.clone(),
                a.scenarios,
                a.edits,
                a.seed,
            );
            assert_eq!(doc["schema"], "chronograph-bench-storage/1");
            assert_eq!(doc["edits_per_scenario"], 8);
            for c in doc["cohorts"].as_array().unwrap() {
                let s = &c["summary"];
                let get = |k: &str| s[k].as_f64().unwrap();
                assert_eq!(c["scenarios"], 4);
                assert!(get("trie_leaf_bytes") > 0.0, "{kind}: {s}");
                assert!(
                    get("bucket_bytes") > 0.0 && get("history_bytes") > 0.0,
                    "{s}"
                );
                // The counting allocator sees nothing a branch retains beyond its footprint
                // except the snapshot object itself.
                let other = get("other_bytes");
                assert!(
                    (0.0..1024.0).contains(&other),
                    "{kind}/{}: {other}",
                    c["cohort"]
                );
            }
        }
        // A branch gets the requested number of edits, however few.
        for edits in ["1", "2", "3", "4"] {
            let a = args(&["storage", "--scenarios", "2", "--edits", edits]).unwrap();
            let doc = storage::run(
                a.generator,
                a.profile,
                &a.workload,
                a.kind == Kind::Sssp,
                a.cohorts.clone(),
                a.scenarios,
                a.edits,
                a.seed,
            );
            for c in doc["cohorts"].as_array().unwrap() {
                for r in c["records"].as_array().unwrap() {
                    assert_eq!(r["edits"].to_string(), edits, "{}", c["cohort"]);
                    assert_eq!(r["edits"], r["edits_requested"]);
                }
            }
        }
    }

    #[test]
    fn a_merge_retains_what_its_footprint_counts() {
        let _serial = serial();
        let mut g = chronograph_core::Graph::directed();
        g.add_nodes((0..64).map(|i| i.to_string())).unwrap();
        g.add_edges((1..64).map(|i| ("0".to_string(), i.to_string(), 1)))
            .unwrap();
        let base = g.commit("base");
        let live = memory::live();
        // Two merges from one side branch, whose own versions are dropped.
        let merged = {
            let mut side = base.branch();
            let mut commit = |hub: u32, message: &str| {
                side.add_edges((10..64).map(|i| (hub.to_string(), i.to_string(), 1)))
                    .unwrap();
                side.commit(message)
            };
            let first = commit(1, &"x".repeat(100_000));
            commit(2, "");
            let second = commit(3, &"y".repeat(50_000));
            let one = chronograph_core::merge(&base, &first, "one").unwrap();
            chronograph_core::merge(&one, &second, "two").unwrap()
        };
        let retained = memory::live() - live;
        let footprint = merged.storage_footprint(&base);
        assert!(footprint.history_bytes > 150_000);
        // Beyond the footprint only the snapshot object itself is left.
        let other = retained as i64 - footprint.total_bytes() as i64;
        assert!((0..1024).contains(&other), "{other} of {retained}");
    }

    #[test]
    fn retained_bytes_exclude_the_harness_records() {
        let _serial = serial();
        // Identical retained handles, records of very different sizes allocated in between.
        for record_size in [10, 100_000] {
            let live_before = memory::live();
            let (mut kept, mut records) = (Vec::new(), Vec::new());
            for _ in 0..10 {
                kept.push(vec![1u8; 4096]);
                records.push(json!({ "note": "x".repeat(record_size) }));
            }
            let m = cohort_memory(live_before, memory::peak(), kept, &[records.as_slice()]);
            let per_sibling = m["bytes_per_retained_sibling"].as_f64().unwrap();
            assert!(
                (per_sibling - 4096.0).abs() < 512.0,
                "{record_size}: {per_sibling}"
            );
            assert_eq!(m["retained"], 10);
            let harness = m["harness_record_bytes"].as_u64().unwrap();
            assert!(
                harness >= 10 * record_size as u64,
                "{record_size}: {harness}"
            );
            // Everything above the baseline after the drop is the bookkeeping itself.
            assert!(m["residual_after_drop"].as_i64().unwrap().abs() < 64 << 10);
        }
    }

    #[test]
    fn process_peak_covers_every_cohort_and_the_setup() {
        let _serial = serial();
        // The larger cohort first: global shortcuts change most labels of every retained sibling.
        let doc = smoke_run(&[
            "--method",
            "C",
            "--family",
            "retain",
            "--cohorts",
            "global,nonimproving",
        ]);
        let process = doc["memory"]["process_live_peak"].as_u64().unwrap();
        let peaks: Vec<u64> = doc["cohorts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["memory"]["peak_during"].as_u64().unwrap())
            .collect();
        assert!(peaks[0] > peaks[1], "{peaks:?}");
        assert!(process >= peaks[0], "{process} < {peaks:?}");
        assert!(process >= doc["memory"]["live_after_setup"].as_u64().unwrap());
    }

    #[test]
    fn every_method_records_the_same_plan_fingerprints() {
        let _serial = serial();
        let docs: Vec<Value> = ["A", "B", "C"]
            .iter()
            .map(|m| smoke_run(&["--method", m, "--cohorts", "local,delete"]))
            .collect();
        let digest = &docs[0]["plan_digest"];
        assert_eq!(digest.as_str().map(str::len), Some(16));
        let scenario_digests = |d: &Value| -> Vec<Value> {
            d["cohorts"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|c| c["records"].as_array().unwrap().clone())
                .map(|r| r["scenario_digest"].clone())
                .collect()
        };
        let first = scenario_digests(&docs[0]);
        assert_eq!(first.len(), 4);
        assert!(first.iter().all(Value::is_string));
        for d in &docs {
            assert_eq!(d["schema"], "chronograph-bench/2");
            assert_eq!(&d["plan_digest"], digest);
            assert_eq!(scenario_digests(d), first);
        }
        // Another seed, another plan; another cohort selection, another plan fingerprint.
        assert_ne!(
            &smoke_run(&["--seed", "7", "--cohorts", "local,delete"])["plan_digest"],
            digest
        );
        assert_ne!(&smoke_run(&["--cohorts", "local"])["plan_digest"], digest);
    }

    /// Materialized changes of methods A, B and C for one scenario (normalized to A's form),
    /// each with the mismatches its verification found.
    fn materialize_all(kind: &str, graph: BaseGraph, sc: &Scenario) -> Vec<(Materialized, u64)> {
        let mut s = Setup {
            oracle: Oracle::new(&graph),
            names: Named::new(graph.n),
            probes: probes(graph.n, 1),
            base_components: Vec::new(),
            graph,
        };
        if kind == "conn" {
            s.base_components = s.oracle.components(&Scenario::default()).0;
        }
        let base_oracle = s.oracle.distances(&Scenario::default(), s.graph.source);
        ["A", "B", "C"]
            .iter()
            .map(|m| {
                let a = args(&["run", "--kind", kind, "--method", m]).unwrap();
                let (base, _) = build_base(&a, &s);
                let out = run_scenario(&a, &s, &base, sc);
                assert_eq!(out.record["materialized_changes"], out.materialized.len());
                let mut rec = out.record;
                let got = out.materialized.normalized();
                let copy = match &got {
                    Materialized::Distances(v) => Materialized::Distances(v.clone()),
                    Materialized::Components(v) => Materialized::Components(v.clone()),
                    Materialized::PathDiff(_) => unreachable!(),
                };
                verify(&a, &s, sc, 0, &out.live, &base_oracle, copy, &mut rec);
                assert_eq!(rec["materialized_verified"], true);
                (got, rec["mismatches"].as_u64().unwrap())
            })
            .collect()
    }

    #[test]
    fn every_method_materializes_the_same_changes() {
        let _serial = serial();
        // Directed, source 0: 2 improves, 4 and 5 become unreachable, 6 becomes reachable,
        // 1 and 3 keep their distance.
        let graph = BaseGraph {
            n: 7,
            directed: true,
            source: 0,
            edges: vec![(0, 1, 5), (1, 2, 1), (0, 3, 2), (3, 4, 2), (4, 5, 1)],
        };
        let sc = Scenario {
            commits: vec![
                vec![Edit::Add(0, 2, 1), Edit::Remove(3, 4)],
                vec![Edit::Add(3, 6, 3)],
            ],
            requested: 3,
        };
        let want = Materialized::Distances(vec![
            (2, Some(6), Some(1)),
            (4, Some(4), None),
            (5, Some(5), None),
            (6, None, Some(5)),
        ]);
        for (got, mismatches) in materialize_all("sssp", graph, &sc) {
            assert_eq!((&got, mismatches), (&want, 0));
        }
        // Undirected: {0,1,2} and {3,4} merge, {5,6,7} splits into {5} and {6,7}, {8} stays.
        let graph = BaseGraph {
            n: 9,
            directed: false,
            source: 0,
            edges: vec![(0, 1, 1), (1, 2, 1), (3, 4, 1), (5, 6, 1), (6, 7, 1)],
        };
        let sc = Scenario {
            commits: vec![vec![Edit::Add(2, 3, 1), Edit::Remove(5, 6)]],
            requested: 2,
        };
        let want = Materialized::Components(vec![(3, 3, 0), (4, 3, 0), (6, 5, 6), (7, 5, 6)]);
        for (got, mismatches) in materialize_all("conn", graph.clone(), &sc) {
            assert_eq!((&got, mismatches), (&want, 0));
        }
        // A wrong materialization is a mismatch even when every probed vertex agrees.
        let a = args(&["run", "--kind", "conn", "--method", "A"]).unwrap();
        let mut s = Setup {
            oracle: Oracle::new(&graph),
            names: Named::new(graph.n),
            probes: probes(graph.n, 1),
            base_components: Vec::new(),
            graph,
        };
        s.base_components = s.oracle.components(&Scenario::default()).0;
        let (base, _) = build_base(&a, &s);
        let out = run_scenario(&a, &s, &base, &sc);
        let mut rec = out.record;
        let wrong = Materialized::Components(vec![(3, 3, 0), (4, 3, 0)]);
        verify(&a, &s, &sc, 0, &out.live, &[], wrong, &mut rec);
        assert_eq!(rec["mismatches"], 1);
    }
}

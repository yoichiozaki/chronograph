//! G6: property-based campaign over random version trees (proptest, shrinkable inputs).
//!
//! Every generated history is replayed against an independent plain-map model:
//! * logical graph content vs the model after every commit (and atomicity of failing edits),
//! * shortest paths vs Bellman-Ford on the model (witness validity included) for three indexes
//!   advanced along every branch: conservative forward, dynamic forward and dynamic reverse,
//! * connectivity vs model traversal (conservative undirected; dynamic, weak for directed graphs),
//! * the 0.3 indexes, all with the dynamic policy: strongly connected components and
//!   acyclicity vs mutual reachability (directed), triangle counts vs triple enumeration and
//!   core numbers vs the k-core definition (undirected), maximum flow value and minimal cut vs
//!   Edmonds-Karp (both),
//! * canonical serialization round trips of every version,
//! * three-way merges of each branch tip with a retained version vs an independent model, with
//!   every index of `ours` advanced to each successful merge commit and checked like any other
//!   version (the indexes of a `theirs` that is not an ancestor must refuse the merge commit),
//! * algebraic identities (monotonicity under insertions, no component splits under
//!   insertions, inverse diffs, empty self diffs, commuting edits).
//!
//! Quick runs (default, used by PR checks): 64 cases per test with a fixed seed. The full
//! campaign sets `CHRONOGRAPH_PROPTEST_CASES=1000` (and optionally `CHRONOGRAPH_PROPTEST_SEED`).
//! A failure writes the seed, the minimized history (including parent selectors) and the
//! discrepancy to `build/evidence/proptest-failures/` (ignored by git).

mod common;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt::Write as _;

use chronograph_core::{
    Components, ConnectivityOptions, CoreNumbers, Direction, Error, ErrorKind, Graph, GraphDiff,
    MaxFlow, ShortestPaths, Snapshot, SsspOptions, StrongComponents, Triangles, UpdateMode,
    UpdatePolicy, Value, common_ancestor, connectivity, diff, merge, sssp,
};
use common::{Model, assert_witness, content, model_content, three_way};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestError, TestRunner};

const BASE_NODES: u8 = 8;
const NAME_SPACE: u8 = 10;
const SOURCE: &str = "n0";
const SINK: &str = "n1";
const MIN_SUCCESSFUL_EDITS: usize = 20;

/// Per-test campaign counters (libtest runs each test on its own thread) so coverage is
/// observable, not assumed.
#[derive(Default)]
struct Counters {
    histories: Cell<u64>,
    edits: Cell<u64>,
    failed_edits: Cell<u64>,
    commits: Cell<u64>,
    incremental: Cell<u64>,
    rebuild: Cell<u64>,
    dynamic_incremental: Cell<u64>,
    dynamic_rebuild: Cell<u64>,
    merges: Cell<u64>,
    merge_conflicts: Cell<u64>,
    /// Successful merges whose commit every index of `ours` was advanced to and checked against
    /// the model.
    merge_index_checks: Cell<u64>,
    /// Successful merges that every index of a non-ancestor `theirs` refused.
    merge_rejections: Cell<u64>,
    max_depth: Cell<u64>,
    strong_incremental: Cell<u64>,
    triangles_incremental: Cell<u64>,
    cores_incremental: Cell<u64>,
    flow_incremental: Cell<u64>,
}

thread_local! {
    static COUNTERS: Counters = Counters::default();
}

fn bump(f: impl Fn(&Counters) -> &Cell<u64>) {
    COUNTERS.with(|c| f(c).set(f(c).get() + 1));
}

#[derive(Clone, Debug)]
pub enum Op {
    AddNode(u8),
    RemoveNode(u8),
    AddEdge(u8, u8, u64),
    RemoveEdge(u8, u8),
    SetWeight(u8, u8, u64),
    AddNodes(Vec<u8>),
    AddEdges(Vec<(u8, u8, u64)>),
    RemoveNodes(Vec<u8>),
    RemoveEdges(Vec<(u8, u8)>),
    SetWeights(Vec<(u8, u8, u64)>),
}

/// A workspace branched from `versions[parent % versions.len()]` that commits `commits` in order.
#[derive(Clone, Debug)]
pub struct Branch {
    pub parent: usize,
    pub commits: Vec<Vec<Op>>,
}

#[derive(Clone, Debug)]
pub struct History {
    pub branches: Vec<Branch>,
}

fn name(i: u8) -> String {
    format!("n{i}")
}

fn base_model(directed: bool) -> Model {
    let mut m = Model::new(directed);
    m.nodes.extend((0..BASE_NODES).map(name));
    m
}

/// Expected outcome of `op` on the model (independent of the library). On success the model is
/// updated; on failure it is left unchanged and the expected error class is returned.
fn model_apply(m: &mut Model, op: &Op) -> Option<ErrorKind> {
    let has = |m: &Model, i: u8| m.nodes.contains(&name(i));
    match op {
        Op::AddNode(u) => {
            if has(m, *u) {
                return Some(ErrorKind::InvalidValue);
            }
            m.nodes.insert(name(*u));
        }
        Op::RemoveNode(u) => {
            if !has(m, *u) {
                return Some(ErrorKind::NotFound);
            }
            let n = name(*u);
            m.nodes.remove(&n);
            m.edges.retain(|(a, b), _| a != &n && b != &n);
        }
        Op::AddEdge(u, v, w) => {
            if !has(m, *u) || !has(m, *v) {
                return Some(ErrorKind::NotFound);
            }
            let key = m.key(&name(*u), &name(*v));
            if m.edges.contains_key(&key) {
                return Some(ErrorKind::InvalidValue);
            }
            m.edges.insert(key, *w);
        }
        Op::RemoveEdge(u, v) | Op::SetWeight(u, v, _) => {
            let key = m.key(&name(*u), &name(*v));
            if !has(m, *u) || !has(m, *v) || !m.edges.contains_key(&key) {
                return Some(ErrorKind::NotFound);
            }
            match op {
                Op::SetWeight(_, _, w) => m.edges.insert(key, *w),
                _ => m.edges.remove(&key),
            };
        }
        Op::AddNodes(ids) => {
            let mut seen = BTreeSet::new();
            if ids.iter().any(|i| !seen.insert(*i) || has(m, *i)) {
                return Some(ErrorKind::InvalidValue);
            }
            m.nodes.extend(ids.iter().map(|i| name(*i)));
        }
        Op::AddEdges(edges) => {
            let mut keys = BTreeSet::new();
            for (u, v, _) in edges {
                if !has(m, *u) || !has(m, *v) {
                    return Some(ErrorKind::NotFound);
                }
                let key = m.key(&name(*u), &name(*v));
                if m.edges.contains_key(&key) || !keys.insert(key) {
                    return Some(ErrorKind::InvalidValue);
                }
            }
            for (u, v, w) in edges {
                let key = m.key(&name(*u), &name(*v));
                m.edges.insert(key, *w);
            }
        }
        Op::RemoveNodes(ids) => {
            let mut seen = BTreeSet::new();
            for i in ids {
                if !has(m, *i) {
                    return Some(ErrorKind::NotFound);
                }
                if !seen.insert(*i) {
                    return Some(ErrorKind::InvalidValue);
                }
            }
            for i in ids {
                let n = name(*i);
                m.nodes.remove(&n);
                m.edges.retain(|(a, b), _| a != &n && b != &n);
            }
        }
        Op::RemoveEdges(pairs) => {
            let mut keys = BTreeSet::new();
            for (u, v) in pairs {
                let key = m.key(&name(*u), &name(*v));
                if !has(m, *u) || !has(m, *v) || !m.edges.contains_key(&key) {
                    return Some(ErrorKind::NotFound);
                }
                if !keys.insert(key) {
                    return Some(ErrorKind::InvalidValue);
                }
            }
            for key in keys {
                m.edges.remove(&key);
            }
        }
        Op::SetWeights(triples) => {
            let mut keys = BTreeSet::new();
            for (u, v, _) in triples {
                let key = m.key(&name(*u), &name(*v));
                if !has(m, *u) || !has(m, *v) || !m.edges.contains_key(&key) {
                    return Some(ErrorKind::NotFound);
                }
                if !keys.insert(key) {
                    return Some(ErrorKind::InvalidValue);
                }
            }
            for (u, v, w) in triples {
                let key = m.key(&name(*u), &name(*v));
                m.edges.insert(key, *w);
            }
        }
    }
    None
}

/// Number of edits that succeed when the history is replayed on models only.
fn successful_edits(directed: bool, h: &History) -> usize {
    let mut models = vec![base_model(directed)];
    let mut ok = 0;
    for b in &h.branches {
        let mut m = models[b.parent % models.len()].clone();
        for ops in &b.commits {
            for op in ops {
                ok += usize::from(model_apply(&mut m, op).is_none());
            }
            models.push(m.clone());
        }
    }
    ok
}

fn weight() -> impl Strategy<Value = u64> {
    prop_oneof![12 => 0u64..10, 1 => Just(u64::MAX)]
}

fn node() -> impl Strategy<Value = u8> {
    0..NAME_SPACE
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => node().prop_map(Op::AddNode),
        1 => node().prop_map(Op::RemoveNode),
        7 => (node(), node(), weight()).prop_map(|(u, v, w)| Op::AddEdge(u, v, w)),
        2 => (node(), node()).prop_map(|(u, v)| Op::RemoveEdge(u, v)),
        4 => (node(), node(), weight()).prop_map(|(u, v, w)| Op::SetWeight(u, v, w)),
        1 => prop::collection::vec(node(), 1..4).prop_map(Op::AddNodes),
        2 => prop::collection::vec((node(), node(), weight()), 1..5).prop_map(Op::AddEdges),
        1 => prop::collection::vec(node(), 1..3).prop_map(Op::RemoveNodes),
        1 => prop::collection::vec((node(), node()), 1..4).prop_map(Op::RemoveEdges),
        1 => prop::collection::vec((node(), node(), weight()), 1..4).prop_map(Op::SetWeights),
    ]
}

fn history(directed: bool) -> impl Strategy<Value = History> {
    let branch = (
        any::<usize>(),
        prop::collection::vec(prop::collection::vec(op(), 1..7), 1..4),
    );
    prop::collection::vec(branch, 5..12)
        .prop_map(|bs| History {
            branches: bs
                .into_iter()
                .map(|(parent, commits)| Branch { parent, commits })
                .collect(),
        })
        .prop_filter("at least 20 successful edits per history", move |h| {
            successful_edits(directed, h) >= MIN_SUCCESSFUL_EDITS
        })
}

fn graph_apply(g: &mut Graph, op: &Op) -> chronograph_core::Result<()> {
    match op {
        Op::AddNode(u) => g.add_node(&name(*u)),
        Op::RemoveNode(u) => g.remove_node(&name(*u)),
        Op::AddEdge(u, v, w) => g.add_edge(&name(*u), &name(*v), *w),
        Op::RemoveEdge(u, v) => g.remove_edge(&name(*u), &name(*v)),
        Op::SetWeight(u, v, w) => g.set_weight(&name(*u), &name(*v), *w),
        Op::AddNodes(ids) => g.add_nodes(ids.iter().map(|i| name(*i))),
        Op::AddEdges(edges) => g.add_edges(edges.iter().map(|(u, v, w)| (name(*u), name(*v), *w))),
        Op::RemoveNodes(ids) => g.remove_nodes(ids.iter().map(|i| name(*i))),
        Op::RemoveEdges(pairs) => g.remove_edges(pairs.iter().map(|(u, v)| (name(*u), name(*v)))),
        Op::SetWeights(triples) => {
            g.set_weights(triples.iter().map(|(u, v, w)| (name(*u), name(*v), *w)))
        }
    }
}

/// Applies `op` to the workspace and the model and checks that the outcome classes agree.
fn apply(g: &mut Graph, m: &mut Model, op: &Op) -> Result<(), String> {
    let mut next = m.clone();
    let expected = model_apply(&mut next, op);
    let result = graph_apply(g, op);
    bump(|c| &c.edits);
    match (&result, expected) {
        (Ok(()), None) => *m = next,
        (Err(e), Some(kind)) if e.kind() == kind => bump(|c| &c.failed_edits),
        _ => return Err(format!("{op:?}: expected {expected:?}, got {result:?}")),
    }
    // Atomicity: failed or successful, the workspace agrees with the model on its counts.
    if g.node_count() != m.nodes.len() || g.edge_count() != m.edges.len() {
        return Err(format!(
            "after {op:?}: workspace has {}/{} nodes/edges, model {}/{}",
            g.node_count(),
            g.edge_count(),
            m.nodes.len(),
            m.edges.len()
        ));
    }
    Ok(())
}

struct Version {
    snap: Snapshot,
    model: Model,
    /// Index of the parent in the campaign's version list (recorded by the campaign itself, so
    /// ancestry checks do not rely on the library).
    parent: Option<usize>,
    /// Conservative policy, forward.
    paths: Option<ShortestPaths>,
    /// Dynamic policy, forward.
    dynamic: Option<ShortestPaths>,
    /// Dynamic policy, reverse (distances to the source).
    reverse: Option<ShortestPaths>,
    /// Conservative connectivity (undirected lineages only).
    comps: Option<Components>,
    /// Dynamic connectivity (weak for directed lineages).
    dyn_comps: Option<Components>,
    /// Dynamic strongly connected components (directed lineages only).
    strong: Option<StrongComponents>,
    /// Dynamic triangle counts (undirected lineages only).
    triangles: Option<Triangles>,
    /// Dynamic core numbers (undirected lineages only).
    cores: Option<CoreNumbers>,
    /// Dynamic maximum flow from SOURCE to SINK while both exist.
    flow: Option<MaxFlow>,
}

fn dynamic_options() -> SsspOptions {
    SsspOptions::new().with_policy(UpdatePolicy::Dynamic)
}

fn reverse_options() -> SsspOptions {
    dynamic_options().with_direction(Direction::Reverse)
}

fn check_paths(
    what: &str,
    label: &str,
    model: &Model,
    index: Option<&ShortestPaths>,
    reverse: bool,
) -> Result<(), String> {
    let Some(p) = index else {
        if model.nodes.contains(SOURCE) {
            return Err(format!("{what}: source present but no {label} index"));
        }
        return Ok(());
    };
    let expected = if reverse {
        model.distances_to(SOURCE)
    } else {
        model.distances(SOURCE)
    };
    for (node, d) in &expected {
        let got = p
            .distance_to(node)
            .map_err(|e| format!("{what}: {label} distance_to({node}) failed: {e}"))?;
        if got != *d {
            return Err(format!(
                "{what}: {label} distance to {node}: expected {d:?}, got {got:?} (mode {:?})",
                p.mode()
            ));
        }
        if let Some(d) = d {
            let path = p
                .path_to(node)
                .map_err(|e| e.to_string())?
                .ok_or(format!("{what}: {label}: no path to {node}"))?;
            let (from, to) = if reverse {
                (node.as_str(), SOURCE)
            } else {
                (SOURCE, node.as_str())
            };
            catch(&format!("{what}: {label} witness for {node}"), || {
                assert_witness(model, from, to, &path, *d)
            })?;
        }
    }
    Ok(())
}

fn check_components(what: &str, label: &str, model: &Model, c: &Components) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    let mut count = 0;
    for a in &model.nodes {
        let comp = model.component(a);
        if seen.insert(comp.iter().next().cloned()) {
            count += 1;
        }
        for b in &model.nodes {
            if c.connected(a, b).map_err(|e| e.to_string())? != comp.contains(b) {
                return Err(format!(
                    "{what}: {label} connected({a}, {b}) should be {}",
                    comp.contains(b)
                ));
            }
        }
    }
    if c.component_count() != count {
        return Err(format!(
            "{what}: {label} component_count {} != {count}",
            c.component_count()
        ));
    }
    Ok(())
}

/// The 0.3 indexes of one version against the model.
fn check_new_indexes(what: &str, v: &Version) -> Result<(), String> {
    let m = &v.model;
    if let Some(s) = &v.strong {
        let got: Vec<Vec<String>> = s
            .components()
            .iter()
            .map(|c| c.iter().map(|x| x.to_string()).collect())
            .collect();
        if got != m.strong_components() || s.is_acyclic() == m.has_cycle() {
            return Err(format!(
                "{what}: strong components {got:?} (acyclic {}) vs model {:?} (mode {:?})",
                s.is_acyclic(),
                m.strong_components(),
                s.mode()
            ));
        }
    }
    if let Some(t) = &v.triangles {
        let (total, per) = m.triangles();
        let got: Vec<(String, u64)> = t
            .node_triangles()
            .into_iter()
            .map(|(n, c)| (n.to_string(), c))
            .collect();
        if t.triangle_count() != total || got != per.into_iter().collect::<Vec<_>>() {
            return Err(format!("{what}: triangles differ (mode {:?})", t.mode()));
        }
    }
    if let Some(c) = &v.cores {
        let got: Vec<(String, u32)> = c
            .core_numbers()
            .into_iter()
            .map(|(n, k)| (n.to_string(), k))
            .collect();
        if got != m.core_numbers().into_iter().collect::<Vec<_>>() {
            return Err(format!("{what}: core numbers differ (mode {:?})", c.mode()));
        }
    }
    match &v.flow {
        Some(f) => {
            let (value, side) = m.max_flow(SOURCE, SINK);
            let got: Vec<String> = f.source_side().iter().map(|x| x.to_string()).collect();
            if f.value() != value || got != side {
                return Err(format!(
                    "{what}: max flow {} {got:?} vs model {value} {side:?} (mode {:?})",
                    f.value(),
                    f.mode()
                ));
            }
        }
        None if m.nodes.contains(SOURCE) && m.nodes.contains(SINK) => {
            return Err(format!("{what}: terminals present but no flow index"));
        }
        None => {}
    }
    Ok(())
}

/// Advances (or, once both terminals exist again, rebuilds) the dynamic flow index.
fn advance_flow(
    prev: Option<&MaxFlow>,
    snap: &Snapshot,
    model: &Model,
) -> Result<Option<MaxFlow>, String> {
    let present = model.nodes.contains(SOURCE) && model.nodes.contains(SINK);
    match prev {
        Some(f) => match f.at(snap) {
            Ok(x) => Ok(Some(x)),
            Err(Error::SourceMissing(_) | Error::SinkMissing(_)) if !present => Ok(None),
            Err(e) => Err(format!("flow.at failed: {e}")),
        },
        None if present => MaxFlow::build_with(snap, SOURCE, SINK, UpdatePolicy::Dynamic)
            .map(Some)
            .map_err(|e| e.to_string()),
        None => Ok(None),
    }
}

fn catch(what: &str, f: impl FnOnce()) -> Result<(), String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|e| {
        let msg = e
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        format!("{what}: {msg}")
    })
}

fn check_version(v: &Version, what: &str) -> Result<(), String> {
    if content(&v.snap) != model_content(&v.model) {
        return Err(format!(
            "{what}: content differs\n  snapshot {:?}\n  model    {:?}",
            content(&v.snap),
            model_content(&v.model)
        ));
    }
    check_paths(what, "conservative", &v.model, v.paths.as_ref(), false)?;
    check_paths(what, "dynamic", &v.model, v.dynamic.as_ref(), false)?;
    check_paths(what, "dynamic reverse", &v.model, v.reverse.as_ref(), true)?;
    if let Some(c) = &v.comps {
        check_components(what, "conservative components", &v.model, c)?;
    }
    if let Some(c) = &v.dyn_comps {
        check_components(what, "dynamic components", &v.model, c)?;
    }
    check_new_indexes(what, v)?;
    // Canonical serialization: decoding yields the same content, re-encoding the same bytes.
    let bytes = v.snap.to_bytes();
    let back = Snapshot::from_bytes(&bytes).map_err(|e| format!("{what}: from_bytes: {e}"))?;
    if content(&back) != model_content(&v.model) || back.to_bytes() != bytes {
        return Err(format!(
            "{what}: serialization round trip changed the content"
        ));
    }
    Ok(())
}

fn inverse(d: &GraphDiff) -> GraphDiff {
    GraphDiff {
        added_nodes: d.removed_nodes.clone(),
        removed_nodes: d.added_nodes.clone(),
        added_edges: d.removed_edges.clone(),
        removed_edges: d.added_edges.clone(),
        weight_changes: d
            .weight_changes
            .iter()
            .map(|(u, v, a, b)| (u.clone(), v.clone(), *b, *a))
            .collect(),
        ..GraphDiff::default()
    }
}

/// Whether `new` differs from `old` only by node additions, edge insertions and non-increasing
/// weights (decided on the models).
fn insertion_only(old: &Model, new: &Model) -> bool {
    old.nodes.is_subset(&new.nodes)
        && old
            .edges
            .iter()
            .all(|(k, w)| new.edges.get(k).is_some_and(|nw| nw <= w))
}

fn advance_paths(
    prev: Option<&ShortestPaths>,
    snap: &Snapshot,
    model: &Model,
    options: SsspOptions,
) -> Result<Option<ShortestPaths>, String> {
    match prev {
        Some(p) => match p.at(snap) {
            Ok(x) => Ok(Some(x)),
            Err(Error::SourceMissing(_)) if !model.nodes.contains(SOURCE) => Ok(None),
            Err(e) => Err(format!("paths.at failed: {e}")),
        },
        None if model.nodes.contains(SOURCE) => ShortestPaths::build_with(snap, SOURCE, options)
            .map(Some)
            .map_err(|e| e.to_string()),
        None => Ok(None),
    }
}

/// Builds every index of the campaign on `snap`, whose content is `model`.
fn build_version(snap: Snapshot, model: Model) -> Result<Version, String> {
    let directed = model.directed;
    let paths = Some(sssp(&snap, SOURCE).map_err(|e| e.to_string())?);
    let dynamic = Some(
        ShortestPaths::build_with(&snap, SOURCE, dynamic_options()).map_err(|e| e.to_string())?,
    );
    let reverse = Some(
        ShortestPaths::build_with(&snap, SOURCE, reverse_options()).map_err(|e| e.to_string())?,
    );
    let comps = if directed {
        None
    } else {
        Some(connectivity(&snap).map_err(|e| e.to_string())?)
    };
    let dyn_options = ConnectivityOptions::new()
        .with_policy(UpdatePolicy::Dynamic)
        .with_weak(directed);
    let dyn_comps = Some(Components::build_with(&snap, dyn_options).map_err(|e| e.to_string())?);
    let dynamic_policy = UpdatePolicy::Dynamic;
    let strong = if directed {
        Some(StrongComponents::build_with(&snap, dynamic_policy).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let (triangles, cores) = if directed {
        (None, None)
    } else {
        (
            Some(Triangles::build_with(&snap, dynamic_policy).map_err(|e| e.to_string())?),
            Some(CoreNumbers::build_with(&snap, dynamic_policy).map_err(|e| e.to_string())?),
        )
    };
    let flow = advance_flow(None, &snap, &model)?;
    Ok(Version {
        snap,
        model,
        parent: None,
        paths,
        dynamic,
        reverse,
        comps,
        dyn_comps,
        strong,
        triangles,
        cores,
        flow,
    })
}

/// Advances every index of `from` to `snap`, a descendant whose content is `model`.
fn advance_version(
    from: &Version,
    snap: &Snapshot,
    model: &Model,
    what: &str,
) -> Result<Version, String> {
    let at_err = |e: Error| format!("{what}: index.at failed: {e}");
    Ok(Version {
        snap: snap.clone(),
        model: model.clone(),
        parent: None,
        paths: advance_paths(from.paths.as_ref(), snap, model, SsspOptions::new())
            .map_err(|e| format!("{what}: {e}"))?,
        dynamic: advance_paths(from.dynamic.as_ref(), snap, model, dynamic_options())
            .map_err(|e| format!("{what}: dynamic: {e}"))?,
        reverse: advance_paths(from.reverse.as_ref(), snap, model, reverse_options())
            .map_err(|e| format!("{what}: reverse: {e}"))?,
        comps: from
            .comps
            .as_ref()
            .map(|c| c.at(snap))
            .transpose()
            .map_err(|e| format!("{what}: comps.at failed: {e}"))?,
        dyn_comps: from
            .dyn_comps
            .as_ref()
            .map(|c| c.at(snap))
            .transpose()
            .map_err(|e| format!("{what}: dynamic comps.at failed: {e}"))?,
        strong: from
            .strong
            .as_ref()
            .map(|x| x.at(snap))
            .transpose()
            .map_err(at_err)?,
        triangles: from
            .triangles
            .as_ref()
            .map(|x| x.at(snap))
            .transpose()
            .map_err(at_err)?,
        cores: from
            .cores
            .as_ref()
            .map(|x| x.at(snap))
            .transpose()
            .map_err(at_err)?,
        flow: advance_flow(from.flow.as_ref(), snap, model).map_err(|e| format!("{what}: {e}"))?,
    })
}

/// Whether version `a` is version `b` or one of its ancestors, by the campaign's own records.
fn is_ancestor(versions: &[Version], a: usize, b: usize) -> bool {
    let mut at = Some(b);
    while let Some(i) = at {
        if i == a {
            return true;
        }
        at = versions[i].parent;
    }
    false
}

/// Every index of `from` must refuse to advance to `target`, which is not its descendant.
fn check_rejects(from: &Version, target: &Snapshot, what: &str) -> Result<(), String> {
    fn refused<T>(
        what: &str,
        label: &str,
        result: Option<chronograph_core::Result<T>>,
    ) -> Result<(), String> {
        match result {
            None | Some(Err(Error::NotDescendant { .. })) => Ok(()),
            Some(Err(e)) => Err(format!(
                "{what}: {label}.at(non-descendant) failed with {e}, not NotDescendant"
            )),
            Some(Ok(_)) => Err(format!(
                "{what}: {label}.at accepted a version that is not a descendant"
            )),
        }
    }
    refused(what, "paths", from.paths.as_ref().map(|x| x.at(target)))?;
    refused(what, "dynamic", from.dynamic.as_ref().map(|x| x.at(target)))?;
    refused(what, "reverse", from.reverse.as_ref().map(|x| x.at(target)))?;
    refused(what, "comps", from.comps.as_ref().map(|x| x.at(target)))?;
    refused(
        what,
        "dyn_comps",
        from.dyn_comps.as_ref().map(|x| x.at(target)),
    )?;
    refused(what, "strong", from.strong.as_ref().map(|x| x.at(target)))?;
    refused(
        what,
        "triangles",
        from.triangles.as_ref().map(|x| x.at(target)),
    )?;
    refused(what, "cores", from.cores.as_ref().map(|x| x.at(target)))?;
    refused(what, "flow", from.flow.as_ref().map(|x| x.at(target)))
}

/// Merges `ours` with `theirs`, compares the outcome with the three-way model and, on success,
/// advances the indexes of `ours` (and of `theirs` when it is an ancestor) to the merge commit.
fn check_merge(versions: &[Version], ours: usize, theirs: usize, what: &str) -> Result<(), String> {
    let (o, t) = (&versions[ours], &versions[theirs]);
    let lca_id = common_ancestor(&o.snap, &t.snap).map_err(|e| e.to_string())?;
    let lca = versions
        .iter()
        .find(|v| v.snap.version_id() == lca_id)
        .ok_or(format!("{what}: common ancestor {lca_id} is not retained"))?;
    let expected = three_way(&lca.model, &o.model, &t.model);
    match (merge(&o.snap, &t.snap, "merge"), expected) {
        (Ok(m), Some(model)) => {
            bump(|c| &c.merges);
            if content(&m) != model_content(&model) {
                return Err(format!(
                    "{what}: merge of versions {ours} and {theirs} differs from the model"
                ));
            }
            if m.parent_id() != Some(o.snap.version_id()) {
                return Err(format!("{what}: merge commit is not a child of ours"));
            }
            // The merge commit is an ordinary child of `ours`: its indexes advance through the
            // merge's delta, so a delta that misses a change leaves them stale.
            let label = format!("{what}: merge of versions {ours} and {theirs}");
            let merged = advance_version(o, &m, &model, &label)?;
            check_version(&merged, &label)?;
            bump(|c| &c.merge_index_checks);
            if is_ancestor(versions, theirs, ours) {
                let label = format!("{label}, advanced from theirs");
                check_version(&advance_version(t, &m, &model, &label)?, &label)?;
            } else {
                check_rejects(t, &m, &label)?;
                bump(|c| &c.merge_rejections);
            }
        }
        (Err(Error::MergeConflict(c)), None) if !c.is_empty() => bump(|c| &c.merge_conflicts),
        (got, want) => {
            return Err(format!(
                "{what}: merge of versions {ours} and {theirs}: got {:?}, model expects {}",
                got.map(|s| content(&s)),
                if want.is_some() {
                    "success"
                } else {
                    "a conflict"
                }
            ));
        }
    }
    Ok(())
}

fn check_identities(parent: &Version, child: &Version, what: &str) -> Result<(), String> {
    if !diff(&child.snap, &child.snap)
        .map_err(|e| e.to_string())?
        .is_empty()
    {
        return Err(format!("{what}: A diff A is not empty"));
    }
    let forward = diff(&parent.snap, &child.snap).map_err(|e| e.to_string())?;
    if diff(&child.snap, &parent.snap).map_err(|e| e.to_string())? != inverse(&forward) {
        return Err(format!("{what}: reverse diff is not the inverse"));
    }
    if !insertion_only(&parent.model, &child.model) {
        return Ok(());
    }
    if let (Some(old), Some(new)) = (&parent.paths, &child.paths) {
        for n in parent
            .model
            .nodes
            .iter()
            .filter(|n| child.model.nodes.contains(*n))
        {
            let a = old.distance_to(n).map_err(|e| e.to_string())?;
            let b = new.distance_to(n).map_err(|e| e.to_string())?;
            if a.is_some() && (b.is_none() || b > a) {
                return Err(format!(
                    "{what}: insertion increased distance to {n}: {a:?} -> {b:?}"
                ));
            }
        }
    }
    if let (Some(old), Some(new)) = (&parent.comps, &child.comps) {
        for a in &parent.model.nodes {
            for b in &parent.model.nodes {
                if old.connected(a, b).map_err(|e| e.to_string())?
                    && !new.connected(a, b).map_err(|e| e.to_string())?
                {
                    return Err(format!("{what}: insertion split {a} and {b}"));
                }
            }
        }
    }
    Ok(())
}

pub fn run_history(directed: bool, h: &History) -> Result<(), String> {
    bump(|c| &c.histories);
    let model = base_model(directed);
    let root = model.build().commit("root");
    let mut versions = vec![build_version(root, model)?];
    for (bi, branch) in h.branches.iter().enumerate() {
        let start = branch.parent % versions.len();
        let mut work = versions[start].snap.branch();
        let mut model = versions[start].model.clone();
        let mut prev = start;
        for (ci, ops) in branch.commits.iter().enumerate() {
            let what = format!("branch {bi} (parent version {start}) commit {ci}");
            for op in ops {
                apply(&mut work, &mut model, op).map_err(|e| format!("{what}: {e}"))?;
            }
            let snap = work.commit(&format!("b{bi}c{ci}"));
            bump(|c| &c.commits);
            COUNTERS.with(|c| c.max_depth.set(c.max_depth.get().max(snap.depth())));
            let parent = &versions[prev];
            let mut v = advance_version(parent, &snap, &model, &what)?;
            v.parent = Some(prev);
            match v.paths.as_ref().map(ShortestPaths::mode) {
                Some(UpdateMode::Incremental) => bump(|c| &c.incremental),
                Some(UpdateMode::Rebuild) => bump(|c| &c.rebuild),
                _ => {}
            }
            match v.dynamic.as_ref().map(ShortestPaths::mode) {
                Some(UpdateMode::Incremental) => bump(|c| &c.dynamic_incremental),
                Some(UpdateMode::Rebuild) => bump(|c| &c.dynamic_rebuild),
                _ => {}
            }
            let incremental = |mode: Option<UpdateMode>| mode == Some(UpdateMode::Incremental);
            if incremental(v.strong.as_ref().map(StrongComponents::mode)) {
                bump(|c| &c.strong_incremental);
            }
            if incremental(v.triangles.as_ref().map(Triangles::mode)) {
                bump(|c| &c.triangles_incremental);
            }
            if incremental(v.cores.as_ref().map(CoreNumbers::mode)) {
                bump(|c| &c.cores_incremental);
            }
            if incremental(v.flow.as_ref().map(MaxFlow::mode)) {
                bump(|c| &c.flow_incremental);
            }
            check_version(&v, &what)?;
            check_identities(parent, &v, &what)?;
            // Multi-commit jumps from the root indexes straight to this version.
            let what = format!("{what} (jump from root)");
            let jumped = advance_version(&versions[0], &v.snap, &v.model, &what)?;
            check_version(&jumped, &what)?;
            versions.push(v);
            prev = versions.len() - 1;
        }
        // Recheck a pseudo-randomly chosen retained ancestor or sibling, and merge it with the
        // branch tip in both directions.
        let k = branch.parent.wrapping_mul(31).wrapping_add(bi * 7) % versions.len();
        check_version(
            &versions[k],
            &format!("recheck of version {k} after branch {bi}"),
        )?;
        let tip = versions.len() - 1;
        let what = format!("after branch {bi}");
        check_merge(&versions, tip, k, &what)?;
        check_merge(&versions, k, tip, &what)?;
    }
    Ok(())
}

fn config(default_seed: u64) -> (Config, u64) {
    let cases = std::env::var("CHRONOGRAPH_PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64);
    let seed = std::env::var("CHRONOGRAPH_PROPTEST_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_seed);
    let cfg = Config {
        cases,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        max_shrink_iters: 4096,
        max_global_rejects: 100_000,
        ..Config::default()
    };
    (cfg, seed)
}

fn report<T: std::fmt::Debug>(test: &str, seed: u64, err: TestError<T>) -> ! {
    // In the workspace with the other evidence; an unpacked crate writes into its target directory.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let evidence = if root.join("crates/chronograph-core").is_dir() {
        root.join("build/evidence")
    } else {
        env!("CARGO_TARGET_TMPDIR").into()
    };
    let dir = evidence.join("proptest-failures");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("{test}-seed{seed}.txt"));
    let mut text = String::new();
    let _ = writeln!(
        text,
        "test: {test}\nseed: {seed}\nreplay: CHRONOGRAPH_PROPTEST_SEED={seed} cargo test -p chronograph-core --test properties {test}"
    );
    match &err {
        TestError::Fail(reason, minimal) => {
            let _ = writeln!(
                text,
                "discrepancy (expected vs actual): {reason}\nminimized input:\n{minimal:#?}"
            );
        }
        TestError::Abort(reason) => {
            let _ = writeln!(text, "aborted: {reason}");
        }
    }
    let _ = std::fs::write(&path, &text);
    panic!(
        "property failed; details written to {}\n{text}",
        path.display()
    );
}

fn campaign(test: &str, directed: bool, default_seed: u64) {
    let (cfg, seed) = config(default_seed);
    let mut runner = TestRunner::new(cfg);
    let result = runner.run(&history(directed), |h| {
        run_history(directed, &h).map_err(TestCaseError::fail)
    });
    COUNTERS.with(|c| {
        eprintln!(
            "[campaign] {test}: seed={seed} histories_run={} edits={} failing_edits={} commits={} \
             sssp_incremental={} sssp_rebuild={} max_depth={} dynamic_incremental={} \
             dynamic_rebuild={} merges={} merge_conflicts={} merge_index_checks={} \
             merge_rejections={} strong_incremental={} triangles_incremental={} \
             cores_incremental={} flow_incremental={}",
            c.histories.get(),
            c.edits.get(),
            c.failed_edits.get(),
            c.commits.get(),
            c.incremental.get(),
            c.rebuild.get(),
            c.max_depth.get(),
            c.dynamic_incremental.get(),
            c.dynamic_rebuild.get(),
            c.merges.get(),
            c.merge_conflicts.get(),
            c.merge_index_checks.get(),
            c.merge_rejections.get(),
            c.strong_incremental.get(),
            c.triangles_incremental.get(),
            c.cores_incremental.get(),
            c.flow_incremental.get()
        )
    });
    if let Err(e) = result {
        report(test, seed, e);
    }
}

#[test]
fn directed_version_tree_histories() {
    campaign("directed_version_tree_histories", true, 0xC0FFEE);
}

#[test]
fn undirected_version_tree_histories() {
    campaign("undirected_version_tree_histories", false, 0xBEEF);
}

/// A keyed multigraph merge that at once lowers a projected weight (a cheaper parallel edge
/// from `theirs`) and inserts a projected edge: every index of `ours` advances to the merge
/// commit through its delta, without a rebuild, and matches the model of the projection, while
/// the indexes of the sibling `theirs`, which is not an ancestor of the merge commit, refuse it.
#[test]
fn indexes_advance_to_a_keyed_multigraph_merge() {
    let (s, t, a) = (SOURCE, SINK, "n2");
    let none = Vec::<(&str, Value)>::new;
    for directed in [true, false] {
        let what = format!("directed {directed}");
        let projection = |edges: &[(&str, &str, u64)]| {
            let mut m = Model::new(directed);
            m.nodes.extend([s, t, a].map(String::from));
            for &(u, v, w) in edges {
                m.edges.insert(m.key(u, v), w);
            }
            m
        };
        let mut g = Graph::new_multi(directed);
        g.add_nodes([s, t, a]).unwrap();
        g.add_parallel_edge(s, a, Some("base"), 6, none()).unwrap();
        g.add_parallel_edge(a, t, Some("a"), 9, none()).unwrap();
        let base = g.commit("base");
        let mut ours = base.branch();
        ours.add_parallel_edge(s, a, Some("o"), 5, none()).unwrap();
        let mut theirs = base.branch();
        theirs
            .add_parallel_edge(s, a, Some("t"), 2, none())
            .unwrap();
        theirs
            .add_parallel_edge(t, s, Some("cycle"), 7, none())
            .unwrap();
        let (p, q) = (ours.commit("ours"), theirs.commit("theirs"));
        let merged = merge(&p, &q, "merge").unwrap();
        let expected = projection(&[(s, a, 2), (a, t, 9), (t, s, 7)]);
        assert_eq!(merged.parallel_edges_between(s, a).unwrap().len(), 3);

        let from = build_version(p, projection(&[(s, a, 5), (a, t, 9)])).unwrap();
        check_version(&from, &what).unwrap();
        assert_eq!(from.flow.as_ref().unwrap().value(), 5);
        let v = advance_version(&from, &merged, &expected, &what).unwrap();
        check_version(&v, &what).unwrap();
        // The cheaper parallel edge lowers the capacity of the only s-t path in the directed
        // graph; undirected, the new edge adds a second path.
        assert_eq!(
            v.flow.as_ref().unwrap().value(),
            if directed { 2 } else { 9 }
        );
        let distance = v.dynamic.as_ref().unwrap().distance_to(t).unwrap();
        assert_eq!(distance, Some(if directed { 11 } else { 7 }));
        let modes = [
            v.paths.as_ref().map(ShortestPaths::mode),
            v.dynamic.as_ref().map(ShortestPaths::mode),
            v.reverse.as_ref().map(ShortestPaths::mode),
            v.comps.as_ref().map(Components::mode),
            v.dyn_comps.as_ref().map(Components::mode),
            v.strong.as_ref().map(StrongComponents::mode),
            v.triangles.as_ref().map(Triangles::mode),
            v.cores.as_ref().map(CoreNumbers::mode),
            v.flow.as_ref().map(MaxFlow::mode),
        ];
        assert!(
            modes
                .iter()
                .flatten()
                .all(|m| *m == UpdateMode::Incremental),
            "{what}: {modes:?}"
        );

        let sibling = build_version(q, expected.clone()).unwrap();
        check_rejects(&sibling, &merged, &what).unwrap();
    }
}

/// Independent edit sets on disjoint keys commute: applying them in either order, or in one
/// commit versus two, yields the same logical content.
#[test]
fn commuting_edits_yield_equal_content() {
    let strategy = (
        prop::collection::vec((0u8..4, 0u8..4, weight()), 1..8),
        prop::collection::vec((4u8..8, 4u8..8, weight()), 1..8),
        any::<bool>(),
    );
    let (cfg, seed) = config(0xD1FF);
    let mut runner = TestRunner::new(cfg);
    let result = runner.run(&strategy, |(xs, ys, directed)| {
        let base = base_model(directed).build().commit("base");
        let dedup = |edges: &[(u8, u8, u64)]| {
            let mut m = Model::new(directed);
            let mut out = Vec::new();
            for &(u, v, w) in edges {
                if m.edges.insert(m.key(&name(u), &name(v)), w).is_none() {
                    out.push((name(u), name(v), w));
                }
            }
            out
        };
        let (x, y) = (dedup(&xs), dedup(&ys));
        let mut a = base.branch();
        a.add_edges(x.clone()).unwrap();
        a.add_edges(y.clone()).unwrap();
        let a = a.commit("x then y");
        let mut b = base.branch();
        b.add_edges(y.clone()).unwrap();
        let mid = b.commit("y");
        b.add_edges(x.clone()).unwrap();
        let b = b.commit("then x");
        prop_assert_eq!(content(&a), content(&b));
        prop_assert!(diff(&a, &b).unwrap().is_empty());
        prop_assert_eq!(diff(&base, &mid).unwrap().added_edges.len(), y.len());
        Ok(())
    });
    if let Err(e) = result {
        report("commuting_edits_yield_equal_content", seed, e);
    }
}

/// Reduction found by the campaign against the "skipped decrease propagation" mutant
/// (directed, seed 12648430), promoted to a regression test. Parent selectors are sanitized to
/// the effective version indices; branches after the failing commit were dropped.
#[test]
fn regression_reduction_propagation_directed() {
    use Op::*;
    let h = History {
        branches: vec![
            Branch {
                parent: 0,
                commits: vec![vec![AddEdge(0, 0, 0)], vec![RemoveNode(0)]],
            },
            Branch {
                parent: 0,
                commits: vec![
                    vec![AddEdge(0, 1, 0)],
                    vec![AddEdge(2, 4, 0), AddEdge(2, 0, 0)],
                    vec![AddNode(0)],
                ],
            },
            Branch {
                parent: 0,
                commits: vec![vec![AddEdges(vec![(0, 0, 0)])]],
            },
            Branch {
                parent: 4,
                commits: vec![
                    vec![AddEdge(0, 0, 0), RemoveNode(5)],
                    vec![AddEdge(0, 2, 0), AddNode(5)],
                    vec![RemoveEdge(2, 0), AddEdge(0, 3, 0), RemoveNode(0)],
                ],
            },
        ],
    };
    run_history(true, &h).unwrap();
}

/// Reduction found by the campaign against the same mutant (undirected, seed 48879).
#[test]
fn regression_reduction_propagation_undirected() {
    use Op::*;
    let h = History {
        branches: vec![
            Branch {
                parent: 0,
                commits: vec![vec![AddEdge(0, 3, 0)], vec![AddNode(0)], vec![AddNode(0)]],
            },
            Branch {
                parent: 0,
                commits: vec![vec![AddEdge(0, 0, 0)], vec![AddNodes(vec![9])]],
            },
            Branch {
                parent: 5,
                commits: vec![
                    vec![RemoveNode(3)],
                    vec![AddNode(8)],
                    vec![
                        AddEdge(0, 5, 0),
                        AddNodes(vec![3]),
                        AddEdges(vec![(0, 4, 0)]),
                    ],
                ],
            },
            Branch {
                parent: 8,
                commits: vec![
                    vec![AddEdge(0, 4, 0)],
                    vec![RemoveNode(6)],
                    vec![AddEdge(1, 2, 0)],
                ],
            },
            Branch {
                parent: 0,
                commits: vec![
                    vec![RemoveNode(0)],
                    vec![AddNode(8), AddEdge(1, 1, 0)],
                    vec![AddNode(0)],
                ],
            },
            Branch {
                parent: 11,
                commits: vec![
                    vec![RemoveNode(5)],
                    vec![AddEdge(0, 1, 4), RemoveNode(8)],
                    vec![AddEdge(4, 1, 0), AddEdge(0, 2, 1), AddEdge(0, 3, 0)],
                ],
            },
        ],
    };
    run_history(false, &h).unwrap();
}

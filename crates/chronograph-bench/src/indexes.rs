//! `chronograph-bench indexes`: fresh builds (B) against incremental `at()` (C) for the 0.3
//! indexes, the minimum spanning forest and the dominator tree on the same persistent branches.
//!
//! For one index kind and one workload the process builds the base graph and the base index
//! once, then for every scenario of the `insert` and `delete` cohorts branches the base,
//! applies the scenario's edits, commits, and times `Index::build(target)` (B) and
//! `base_index.at(target)` (C, dynamic policy) back to back, alternating which runs first.
//! Outside the timed blocks every C result is compared with the B result on the same version
//! (component partition, triangle counts per node, core numbers, flow value and minimal cut,
//! forest edges, dominator tree); any difference aborts the run, and the document says `verified` only
//! if every scenario, at least one, was compared. The dominator tree's root is the workload's source
//! vertex.

use std::hint::black_box;
use std::time::Instant;

use chronograph_core::{
    CoreNumbers, Dominators, Graph, MaxFlow, Snapshot, SpanningForest, StrongComponents, Triangles,
    UpdatePolicy, WeightedEdge,
};
use serde_json::{Value, json};

use crate::workload::{self, BaseGraph, Generator, Profile};
use crate::{Named, apply_lib, ns};

/// The index kinds measured by this command.
pub const INDEXES: [&str; 6] = ["scc", "triangles", "cores", "flow", "msf", "dom"];

enum Built {
    Scc(StrongComponents),
    Triangles(Triangles),
    Cores(CoreNumbers),
    Flow(MaxFlow),
    Msf(SpanningForest),
    Dom(Dominators),
}

/// The outputs every incremental result must share with a fresh build.
#[derive(PartialEq, Debug)]
enum Answer {
    Scc(Vec<Vec<std::sync::Arc<str>>>),
    Triangles(u64, Vec<(std::sync::Arc<str>, u64)>),
    Cores(Vec<(std::sync::Arc<str>, u32)>),
    Flow(u128, Vec<std::sync::Arc<str>>),
    Msf(u128, Vec<WeightedEdge>),
    Dom(Vec<(std::sync::Arc<str>, std::sync::Arc<str>)>),
}

impl Built {
    fn build(kind: &str, snap: &Snapshot, source: &str, sink: &str) -> Built {
        let p = UpdatePolicy::Dynamic;
        match kind {
            "scc" => Built::Scc(StrongComponents::build_with(snap, p).expect("directed")),
            "triangles" => Built::Triangles(Triangles::build_with(snap, p).expect("undirected")),
            "cores" => Built::Cores(CoreNumbers::build_with(snap, p).expect("undirected")),
            "flow" => Built::Flow(MaxFlow::build_with(snap, source, sink, p).expect("terminals")),
            "msf" => Built::Msf(SpanningForest::build_with(snap, p).expect("undirected")),
            "dom" => Built::Dom(Dominators::build_with(snap, source, p).expect("root")),
            other => panic!("unknown index {other}"),
        }
    }

    fn at(&self, snap: &Snapshot) -> Built {
        match self {
            Built::Scc(x) => Built::Scc(x.at(snap).expect("descendant")),
            Built::Triangles(x) => Built::Triangles(x.at(snap).expect("descendant")),
            Built::Cores(x) => Built::Cores(x.at(snap).expect("descendant")),
            Built::Flow(x) => Built::Flow(x.at(snap).expect("descendant")),
            Built::Msf(x) => Built::Msf(x.at(snap).expect("descendant")),
            Built::Dom(x) => Built::Dom(x.at(snap).expect("descendant")),
        }
    }

    /// Mode, rebuild reason and adjacency entries scanned.
    fn info(&self) -> (&'static str, Option<String>, u64) {
        match self {
            Built::Scc(x) => (
                x.mode().as_str(),
                x.stats().reason.clone(),
                x.stats().scanned_edges,
            ),
            Built::Triangles(x) => (
                x.mode().as_str(),
                x.stats().reason.clone(),
                x.stats().scanned_edges,
            ),
            Built::Cores(x) => (
                x.mode().as_str(),
                x.stats().reason.clone(),
                x.stats().scanned_edges,
            ),
            Built::Flow(x) => (
                x.mode().as_str(),
                x.stats().reason.clone(),
                x.stats().scanned_edges,
            ),
            Built::Msf(x) => (
                x.mode().as_str(),
                x.stats().reason.clone(),
                x.stats().scanned_edges,
            ),
            Built::Dom(x) => (
                x.mode().as_str(),
                x.stats().reason.clone(),
                x.stats().scanned_edges,
            ),
        }
    }

    /// The index's own work counters (deterministic for a given plan).
    fn counters(&self) -> Value {
        match self {
            Built::Scc(x) => {
                let s = x.stats();
                json!({
                    "ordered_insertions": s.ordered_insertions,
                    "searched_insertions": s.searched_insertions,
                    "merged_components": s.merged_components,
                    "verified_removals": s.verified_removals,
                    "tree_repairs": s.tree_repairs,
                    "recomputed_components": s.recomputed_components,
                })
            }
            Built::Triangles(x) => {
                let s = x.stats();
                json!({ "changed_triangles": s.changed_triangles, "changed_nodes": s.changed_nodes })
            }
            Built::Cores(x) => {
                let s = x.stats();
                json!({ "candidates": s.candidates, "promoted": s.promoted, "demoted": s.demoted })
            }
            Built::Flow(x) => {
                let s = x.stats();
                json!({
                    "phases": s.phases,
                    "augmenting_paths": s.augmenting_paths,
                    "repaired_pairs": s.repaired_pairs,
                    "reused_cut": s.reused_cut,
                })
            }
            Built::Msf(x) => {
                let s = x.stats();
                json!({
                    "tree_steps": s.tree_steps,
                    "inserted_edges": s.inserted_edges,
                    "removed_edges": s.removed_edges,
                    "swapped_edges": s.swapped_edges,
                    "reconnected_edges": s.reconnected_edges,
                })
            }
            Built::Dom(x) => {
                let s = x.stats();
                json!({
                    "searched_insertions": s.searched_insertions,
                    "affected_nodes": s.affected_nodes,
                    "moved_nodes": s.moved_nodes,
                    "reached_nodes": s.reached_nodes,
                    "recomputed_regions": s.recomputed_regions,
                    "recomputed_nodes": s.recomputed_nodes,
                    "lost_nodes": s.lost_nodes,
                })
            }
        }
    }

    fn answer(&self) -> Answer {
        match self {
            Built::Scc(x) => Answer::Scc(x.components()),
            Built::Triangles(x) => Answer::Triangles(x.triangle_count(), x.node_triangles()),
            Built::Cores(x) => Answer::Cores(x.core_numbers()),
            Built::Flow(x) => Answer::Flow(x.value(), x.source_side()),
            Built::Msf(x) => Answer::Msf(x.total_weight(), x.edges()),
            Built::Dom(x) => Answer::Dom(x.tree()),
        }
    }

    /// A small value that depends on the result, consumed through `black_box`.
    fn touch(&self) -> u128 {
        match self {
            Built::Scc(x) => x.component_count() as u128,
            Built::Triangles(x) => u128::from(x.triangle_count()),
            Built::Cores(x) => u128::from(x.degeneracy()),
            Built::Flow(x) => x.value(),
            Built::Msf(x) => x.total_weight(),
            Built::Dom(x) => x.reachable_count() as u128,
        }
    }

    /// Parent links the spanning forest's update read or rewrote (`None` for other kinds).
    fn tree_steps(&self) -> Option<u64> {
        match self {
            Built::Msf(x) => Some(x.stats().tree_steps),
            _ => None,
        }
    }
}

/// Runs one (index, workload) process.
#[allow(clippy::too_many_arguments)]
pub fn run(
    generator: Generator,
    profile: Profile,
    workload_name: &str,
    index: &str,
    rep: u64,
    seed: u64,
    scenarios: Option<usize>,
    verify: bool,
) -> Value {
    let directed = matches!(index, "scc" | "flow" | "dom");
    let t = Instant::now();
    let graph: BaseGraph = workload::generate(
        generator,
        workload_name,
        profile.vertices,
        profile.edges,
        seed,
        directed,
    );
    let generation_ns = ns(t);
    let names = Named::new(graph.n);
    let source = names.of(graph.source).to_string();
    let sink = names
        .of(((graph.source as usize + graph.n / 2) % graph.n) as u32)
        .to_string();
    let t = Instant::now();
    let mut g = if directed {
        Graph::directed()
    } else {
        Graph::undirected()
    };
    g.add_nodes(names.nodes.iter().map(String::as_str))
        .expect("unique names");
    g.add_edges(
        graph
            .edges
            .iter()
            .map(|&(u, v, w)| (names.of(u), names.of(v), w)),
    )
    .expect("unique edges");
    let base = g.commit("base");
    let ingest_ns = ns(t);
    drop(g);
    let t = Instant::now();
    let base_index = Built::build(index, &base, &source, &sink);
    let first_index_ns = ns(t);
    let siblings = scenarios.unwrap_or(profile.siblings);
    let (mut measured, mut compared) = (0, 0);
    let mut cohorts = Vec::new();
    for cohort in workload::CONN_COHORTS {
        let plan = workload::conn_plan(generator, &graph, cohort, siblings, profile.edits, seed);
        let mut records = Vec::new();
        for (i, sc) in plan.iter().enumerate() {
            let mut w = base.branch();
            for e in sc.edits() {
                apply_lib(&mut w, &names, e);
            }
            let target = w.commit("scenario");
            drop(w);
            let fresh_first = (i + rep as usize).is_multiple_of(2);
            let (mut b_ns, mut c_ns) = (0, 0);
            let (mut fresh, mut incremental) = (None, None);
            for turn in 0..2 {
                if (turn == 0) == fresh_first {
                    let t = Instant::now();
                    let x = Built::build(index, &target, &source, &sink);
                    black_box(x.touch());
                    b_ns = ns(t);
                    fresh = Some(x);
                } else {
                    let t = Instant::now();
                    let x = base_index.at(&target);
                    black_box(x.touch());
                    c_ns = ns(t);
                    incremental = Some(x);
                }
            }
            let (fresh, incremental) = (fresh.expect("built"), incremental.expect("advanced"));
            if verify {
                let (want, got) = (fresh.answer(), incremental.answer());
                assert!(
                    want == got,
                    "{index}/{workload_name}/{cohort} scenario {i}: incremental result differs"
                );
                compared += 1;
            }
            measured += 1;
            let (mode, reason, scanned) = incremental.info();
            let mut record = json!({
                "b_ns": b_ns, "c_ns": c_ns, "mode": mode, "reason": reason,
                "c_scanned_edges": scanned, "b_scanned_edges": fresh.info().2,
                "c_counters": incremental.counters(),
                "edits": sc.edits().count(), "edits_requested": sc.requested,
            });
            if let Some(steps) = incremental.tree_steps() {
                record["c_tree_steps"] = json!(steps);
            }
            records.push(record);
        }
        cohorts.push(json!({ "cohort": cohort, "records": records }));
    }
    json!({
        "schema": "chronograph-bench-indexes/1",
        "generator": generator.as_str(),
        "profile": profile.name, "workload": workload_name, "index": index, "rep": rep,
        "seed": seed, "directed": directed, "vertices": graph.n, "edges": graph.edges.len(),
        "requested_edges": profile.edges,
        "edits_per_scenario": profile.edits, "policy": "dynamic",
        "verified": measured > 0 && compared == measured,
        "generation_ns": generation_ns, "ingest_ns": ingest_ns, "first_index_ns": first_index_ns,
        "chronograph_core": chronograph_core::VERSION,
        "cohorts": cohorts,
    })
}

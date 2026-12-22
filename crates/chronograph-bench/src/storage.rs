//! `chronograph-bench storage`: the graph storage each retained version adds, without indexes.
//!
//! For one workload the process ingests the base version, then for every scenario of each cohort
//! branches the base, applies the scenario's commits and keeps the final snapshot alive (the
//! retain family of `run`, without an index). Per scenario it records the workspace's
//! copy-on-write counters (`StorageStats`) and the snapshot's `storage_footprint` against the base
//! (unshared trie branches and leaves, adjacency buckets, attribute storage and history). Per
//! cohort the counting allocator measures what dropping the retained snapshots frees; what the
//! footprints do not explain is reported as other allocations (the snapshot objects).
//! Everything reported is a deterministic count of allocated bytes; the ingestion times are the
//! only timings.

use std::time::Instant;

use chronograph_core::{Graph, Snapshot, StorageFootprint};
use serde_json::{Value, json};

use crate::workload::{self, Generator, Profile, Scenario};
use crate::{Named, apply_lib, cohort_memory, memory, ns};

/// The footprint fields, in the order they are reported.
fn footprint_json(f: &StorageFootprint) -> Value {
    json!({
        "trie_branches": f.trie_branches, "trie_branch_bytes": f.trie_branch_bytes,
        "trie_leaves": f.trie_leaves, "trie_leaf_bytes": f.trie_leaf_bytes,
        "buckets": f.buckets, "bucket_entries": f.bucket_entries, "bucket_bytes": f.bucket_bytes,
        "attribute_bytes": f.attribute_bytes, "history_bytes": f.history_bytes,
        "total_bytes": f.total_bytes(),
    })
}

/// Mean of one numeric field over the records of a cohort.
fn mean(records: &[Value], field: &str) -> f64 {
    let sum: f64 = records
        .iter()
        .map(|r| r[field].as_f64().unwrap_or(0.0))
        .sum();
    sum / records.len().max(1) as f64
}

/// Mean of one footprint field over the records of a cohort.
fn mean_footprint(records: &[Value], field: &str) -> f64 {
    let sum: f64 = records
        .iter()
        .map(|r| r["footprint"][field].as_f64().unwrap_or(0.0))
        .sum();
    sum / records.len().max(1) as f64
}

/// Runs one (workload, kind) process: `directed` selects the shortest-path cohorts on the
/// directed workload, otherwise the connectivity cohorts on the undirected one.
#[allow(clippy::too_many_arguments)]
pub fn run(
    generator: Generator,
    profile: Profile,
    workload_name: &str,
    directed: bool,
    cohorts: Option<Vec<String>>,
    scenarios: Option<usize>,
    edits: Option<usize>,
    seed: u64,
) -> Value {
    let graph = workload::generate(
        generator,
        workload_name,
        profile.vertices,
        profile.edges,
        seed,
        directed,
    );
    let siblings = scenarios.unwrap_or(profile.siblings);
    let edits = edits.unwrap_or(profile.edits);
    let cohort_names: Vec<String> = cohorts.unwrap_or_else(|| {
        let defaults: &[&str] = if directed {
            &workload::SSSP_COHORTS
        } else {
            &workload::CONN_COHORTS
        };
        defaults.iter().map(|c| c.to_string()).collect()
    });
    let tree = directed.then(|| workload::shortest_path_tree(&graph));
    let plans: Vec<(String, Vec<Scenario>)> = cohort_names
        .iter()
        .map(|c| {
            let plan = match &tree {
                Some(tree) => {
                    workload::sssp_plan(generator, &graph, tree, c, siblings, edits, seed)
                }
                None => workload::conn_plan(generator, &graph, c, siblings, edits, seed),
            };
            (c.clone(), plan)
        })
        .collect();
    drop(tree);
    let names = Named::new(graph.n);
    // The edge list is built inside the measured window and freed by `add_edges`, so the base
    // bytes hold the graph and the interned names only.
    let live0 = memory::live();
    let edge_list: Vec<(&str, &str, u64)> = graph
        .edges
        .iter()
        .map(|&(u, v, w)| (names.of(u), names.of(v), w))
        .collect();
    let t = Instant::now();
    let mut g = Graph::new(directed);
    g.add_nodes(&names.nodes).expect("unique names");
    let nodes_ns = ns(t);
    let t = Instant::now();
    g.add_edges(edge_list).expect("unique edges");
    let edges_ns = ns(t);
    let t = Instant::now();
    let base: Snapshot = g.commit("base");
    let commit_ns = ns(t);
    drop(g);
    let base_live_bytes = memory::live().saturating_sub(live0);
    let empty = Graph::new(directed).commit("empty");
    let base_footprint = base.storage_footprint(&empty);
    let mut out = Vec::new();
    for (name, plan) in &plans {
        let live_before = memory::live();
        memory::reset_peak();
        let mut kept: Vec<Snapshot> = Vec::with_capacity(plan.len());
        let mut records = Vec::with_capacity(plan.len());
        for sc in plan {
            let mut w = base.branch();
            let mut last = None;
            for commit in &sc.commits {
                for e in commit {
                    apply_lib(&mut w, &names, e);
                }
                last = Some(w.commit(""));
            }
            let snap = last.unwrap_or_else(|| w.commit(""));
            let st = w.storage_stats();
            drop(w);
            let footprint = snap.storage_footprint(&base);
            records.push(json!({
                "edits": sc.edits().count(),
                "edits_requested": sc.requested,
                "commits": sc.commits.len(),
                "trie_nodes_copied": st.trie_nodes_copied,
                "trie_nodes_created": st.trie_nodes_created,
                "buckets_rebuilt": st.buckets_rebuilt,
                "bucket_entries_written": st.bucket_entries_written,
                "footprint": footprint_json(&footprint),
            }));
            kept.push(snap);
        }
        let peak = memory::peak();
        let memory = cohort_memory(live_before, peak, kept, &[records.as_slice()]);
        let per_sibling = memory["bytes_per_retained_sibling"].as_f64().unwrap_or(0.0);
        let footprint_mean = mean_footprint(&records, "total_bytes");
        let edits_mean = mean(&records, "edits");
        let per_edit = |field: &str| mean(&records, field) / edits_mean.max(1.0);
        out.push(json!({
            "cohort": name,
            "scenarios": records.len(),
            "summary": {
                "edits_mean": edits_mean,
                "bytes_per_retained_sibling": per_sibling,
                "trie_branch_bytes": mean_footprint(&records, "trie_branch_bytes"),
                "trie_leaf_bytes": mean_footprint(&records, "trie_leaf_bytes"),
                "bucket_bytes": mean_footprint(&records, "bucket_bytes"),
                "attribute_bytes": mean_footprint(&records, "attribute_bytes"),
                "history_bytes": mean_footprint(&records, "history_bytes"),
                "footprint_bytes": footprint_mean,
                "other_bytes": per_sibling - footprint_mean,
                "bucket_entries_written_per_edit": per_edit("bucket_entries_written"),
                "buckets_rebuilt_per_edit": per_edit("buckets_rebuilt"),
                "trie_nodes_copied_per_edit": per_edit("trie_nodes_copied"),
            },
            "memory": memory,
            "records": records,
        }));
    }
    json!({
        "schema": "chronograph-bench-storage/1",
        "generator": generator.as_str(),
        "chronograph_core": chronograph_core::VERSION,
        "profile": profile.name, "workload": workload_name, "directed": directed, "seed": seed,
        "vertices": graph.n, "edges": graph.edges.len(), "requested_edges": profile.edges,
        "siblings": siblings, "edits_per_scenario": edits,
        "setup": {
            "ingest_nodes_ns": nodes_ns, "ingest_edges_ns": edges_ns, "ingest_commit_ns": commit_ns,
            "base_live_bytes": base_live_bytes,
            "base_footprint": footprint_json(&base_footprint),
        },
        "cohorts": out,
        "unit_note": "memory in bytes requested from the allocator (excludes allocator overhead); times in nanoseconds",
    })
}

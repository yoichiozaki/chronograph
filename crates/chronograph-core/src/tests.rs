//! Internal tests that need access to private storage (pointer identity, lineage metadata).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

use crate::graph::Snapshot;
use crate::symbols::Handle;
use crate::version::VersionMeta;
use crate::*;

/// Without optimization the longest tests with random cases, which take five times as long then, do only
/// one in this many. The cases are the same in every run, and the optimized tests do all of them
/// (`cargo test --profile release-tests`).
pub(crate) const ONE_IN: usize = if cfg!(debug_assertions) { 4 } else { 1 };

fn tokyo() -> Snapshot {
    let mut g = Graph::directed();
    g.add_nodes(["Tokyo", "Nagoya", "Osaka", "Fukuoka"])
        .unwrap();
    g.add_edge("Tokyo", "Nagoya", 3).unwrap();
    g.add_edge("Nagoya", "Osaka", 2).unwrap();
    g.add_edge("Tokyo", "Osaka", 9).unwrap();
    g.add_edge("Osaka", "Fukuoka", 4).unwrap();
    g.commit("baseline")
}

fn handle(s: &Snapshot, id: &str) -> Handle {
    s.resolve(id).unwrap()
}

fn meta_weak(s: &Snapshot) -> Weak<VersionMeta> {
    Arc::downgrade(&s.inner.meta)
}

#[test]
fn tokyo_what_if_with_fresh_recomputation() {
    let base = tokyo();
    let paths = sssp(&base, "Tokyo").unwrap();
    let mut express = base.branch();
    express.add_edge("Tokyo", "Fukuoka", 6).unwrap();
    let express = express.commit("new link");
    let mut outage = base.branch();
    outage.remove_edge("Nagoya", "Osaka").unwrap();
    let outage = outage.commit("closure");
    // Fresh builds on each branch (explicit full recomputation).
    let fast = sssp(&express, "Tokyo").unwrap();
    let slow = sssp(&outage, "Tokyo").unwrap();
    assert_eq!(paths.distance_to("Fukuoka").unwrap(), Some(9));
    assert_eq!(fast.distance_to("Fukuoka").unwrap(), Some(6));
    assert_eq!(slow.distance_to("Fukuoka").unwrap(), Some(13));
    // Parent untouched by both branches.
    assert_eq!(base.edge_count(), 4);
    assert!(base.has_edge("Nagoya", "Osaka"));
    assert!(!base.has_edge("Tokyo", "Fukuoka"));
    assert_eq!(
        sssp(&base, "Tokyo")
            .unwrap()
            .distance_to("Fukuoka")
            .unwrap(),
        Some(9)
    );
}

#[test]
fn siblings_are_isolated_from_each_other_and_from_parent() {
    let base = tokyo();
    let mut left = base.branch();
    let mut right = base.branch();
    left.add_node("Sendai").unwrap();
    left.add_edge("Tokyo", "Sendai", 4).unwrap();
    right.set_weight("Tokyo", "Nagoya", 1).unwrap();
    right.remove_node("Fukuoka").unwrap();
    // Uncommitted edits are invisible everywhere else.
    assert!(!right.has_node("Sendai"));
    assert!(!base.has_node("Sendai"));
    assert_eq!(base.weight("Tokyo", "Nagoya").unwrap(), 3);
    let l = left.commit("left");
    let r = right.commit("right");
    assert!(l.has_node("Fukuoka"));
    assert!(!r.has_node("Fukuoka"));
    assert!(!r.has_node("Sendai"));
    assert_eq!(l.weight("Tokyo", "Nagoya").unwrap(), 3);
    assert_eq!(r.weight("Tokyo", "Nagoya").unwrap(), 1);
    assert_eq!(base.node_count(), 4);
    assert_eq!(base.edges().len(), 4);
    // Sibling node handles are lineage-global: "Sendai" means the same thing everywhere.
    let mut r2 = r.branch();
    r2.add_node("Sendai").unwrap();
    let r2 = r2.commit("");
    assert_eq!(handle(&r2, "Sendai"), handle(&l, "Sendai"));
    assert_eq!(l.parent_id(), Some(base.version_id()));
    assert_eq!(r.parent_id(), Some(base.version_id()));
    assert_ne!(l.version_id(), r.version_id());
}

#[test]
fn branching_and_unchanged_commits_share_the_whole_trie() {
    let base = tokyo();
    let g = base.branch();
    assert!(g.state.nodes.ptr_eq(&base.state().nodes));
    let mut g = g;
    let same = g.commit("no edits");
    assert!(same.state().nodes.ptr_eq(&base.state().nodes));
    assert_ne!(same.version_id(), base.version_id());
    assert_eq!(same.parent_id(), Some(base.version_id()));
    let again = g.commit("still nothing");
    assert_ne!(again.version_id(), same.version_id());
    assert!(diff(&base, &again).unwrap().is_empty());
}

#[test]
fn weights_set_to_what_they_are_share_the_storage() {
    for directed in [true, false] {
        let ids: Vec<String> = (0..400).map(|i| format!("n{i:03}")).collect();
        let mut g = Graph::new(directed);
        g.add_nodes(&ids).unwrap();
        let mut table: Vec<(&str, &str, u64)> = (0..400)
            .map(|i| (ids[i].as_str(), ids[(i * 7 + 1) % 400].as_str(), i as u64))
            .collect();
        table.push((&ids[5], &ids[5], 3));
        g.add_edges(table.iter().copied()).unwrap();
        let base = g.commit("base");
        // One by one and as a table, the nodes of an undirected edge in either order.
        for batch in [true, false] {
            let mut w = base.branch();
            if batch {
                let turned = |&(u, v, x)| if directed { (u, v, x) } else { (v, u, x) };
                w.set_weights(table.iter().map(turned)).unwrap();
            } else {
                for &(u, v, x) in &table {
                    w.set_weight(u, v, x).unwrap();
                }
            }
            assert!(w.has_uncommitted_edits());
            assert_eq!(w.storage_stats(), base.branch().storage_stats());
            let same = w.commit("the same table");
            assert!(same.state().nodes.ptr_eq(&base.state().nodes));
            assert!(diff(&base, &same).unwrap().is_empty());
        }
        // Three rows of a table that differ cost what they cost alone.
        let mut changed = table.clone();
        for i in [3, 150, 399] {
            changed[i].2 += 1_000;
        }
        let (mut whole, mut alone) = (base.branch(), base.branch());
        whole.set_weights(changed.iter().copied()).unwrap();
        alone
            .set_weights([3, 150, 399].map(|i| changed[i]))
            .unwrap();
        assert_eq!(whole.storage_stats(), alone.storage_stats());
        let (whole, alone) = (whole.commit(""), alone.commit(""));
        assert!(whole.to_bytes() == alone.to_bytes());
        assert_eq!(diff(&base, &whole).unwrap().len(), 3);
        // Setting a weight back to that of the parent is written, and the diff is empty.
        let mut w = base.branch();
        w.set_weight(table[3].0, table[3].1, 77).unwrap();
        w.set_weight(table[3].0, table[3].1, table[3].2).unwrap();
        let back = w.commit("back");
        assert!(diff(&base, &back).unwrap().is_empty());
        // Errors come before anything is skipped.
        let mut w = base.branch();
        let twice = w.set_weights([table[1], table[2], table[1]]);
        assert!(matches!(twice, Err(Error::DuplicateEdge(..))), "{twice:?}");
        let missing = w.set_weights([table[1], (&ids[0], "x", 1)]);
        assert!(
            matches!(missing, Err(Error::NodeNotFound(_))),
            "{missing:?}"
        );
        assert!(!w.has_uncommitted_edits());
    }
}

#[test]
fn single_sparse_edit_shares_unrelated_leaves_and_buckets() {
    let n = 20_000usize;
    let mut g = Graph::directed();
    g.add_nodes((0..n).map(|i| format!("n{i:05}"))).unwrap();
    g.add_edges((0..n).map(|i| {
        (
            format!("n{i:05}"),
            format!("n{:05}", (i * 7 + 1) % n),
            (i % 13) as u64,
        )
    }))
    .unwrap();
    let base = g.commit("base");
    let mut child = base.branch();
    child.set_weight("n00010", "n00071", 99).unwrap();
    let st = child.storage_stats();
    let child = child.commit("one edit");
    let report = child.storage_sharing(&base);
    // Two node entries change (tail out-bucket, head in-bucket) → at most two leaves differ.
    assert!(report.leaves - report.shared_leaves <= 2, "{report:?}");
    assert!(report.leaves > 600);
    // Exactly the two touched buckets were rebuilt; every other bucket is shared.
    assert_eq!(report.buckets - report.shared_buckets, 2, "{report:?}");
    assert_eq!(st.buckets_rebuilt, 2);
    assert_eq!(st.bucket_entries_written, 2);
    // Path copying copied O(height) trie nodes per touched entry, not the trie.
    assert!(st.trie_nodes_copied <= 8, "{st:?}");
    let (hu, hv) = (handle(&base, "n00010"), handle(&base, "n00071"));
    assert_ne!(
        base.state().nodes.leaf_identity(hu as usize),
        child.state().nodes.leaf_identity(hu as usize)
    );
    let far = handle(&base, "n15000");
    assert_eq!(
        base.state().nodes.leaf_identity(far as usize),
        child.state().nodes.leaf_identity(far as usize)
    );
    let bucket = |s: &Snapshot, h: Handle, incoming: bool| {
        let e = s.state().entry(h).unwrap();
        if incoming {
            e.inc.clone()
        } else {
            e.out.clone()
        }
    };
    assert!(bucket(&base, far, false).same_allocation(&bucket(&child, far, false)));
    assert!(!bucket(&base, hv, true).same_allocation(&bucket(&child, hv, true)));
    assert_eq!(base.weight("n00010", "n00071").unwrap(), 10);
    assert_eq!(child.weight("n00010", "n00071").unwrap(), 99);
}

#[test]
fn storage_footprint_counts_exactly_the_unshared_allocations() {
    use crate::graph::Adj;
    use crate::pvec::arc_slice_bytes;
    // A permutation (i -> 7i + 1 mod n): every node has one outgoing and one incoming arc.
    let n = 5_000usize;
    let ids: Vec<String> = (0..n).map(|i| format!("n{i:05}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(&ids).unwrap();
    g.add_edges((0..n).map(|i| (ids[i].as_str(), ids[(i * 7 + 1) % n].as_str(), 1)))
        .unwrap();
    let base = g.commit("base");
    assert_eq!(base.storage_footprint(&base), StorageFootprint::default());
    // An empty commit shares the whole graph and adds its history only.
    let same = base.branch().commit("no edits");
    let f = same.storage_footprint(&base);
    assert!(f.history_bytes > 0);
    assert_eq!(f.total_bytes(), f.history_bytes);
    // One reweight: two buckets of one entry, and the trie nodes the edit copied.
    let mut w = base.branch();
    w.set_weight("n00010", "n00071", 99).unwrap();
    let st = w.storage_stats();
    let child = w.commit("one edit");
    let f = child.storage_footprint(&base);
    let sharing = child.storage_sharing(&base);
    assert_eq!(
        (f.buckets, f.bucket_entries),
        (2, st.bucket_entries_written)
    );
    assert_eq!(f.bucket_bytes, 2 * arc_slice_bytes::<Adj>(1));
    assert_eq!(f.trie_leaves, sharing.leaves - sharing.shared_leaves);
    assert_eq!(
        f.trie_branches + f.trie_leaves,
        st.trie_nodes_copied + st.trie_nodes_created
    );
    assert_eq!(f.attribute_bytes, 0);
    assert!(f.history_bytes > same.storage_footprint(&base).history_bytes);
    // Against an empty snapshot of another lineage: the whole graph, and no history.
    let empty = Graph::directed().commit("empty");
    let all = base.storage_footprint(&empty);
    let own = base.storage_sharing(&base);
    assert_eq!(all.trie_leaves, own.leaves);
    assert_eq!(all.trie_branches + all.trie_leaves, own.trie_nodes);
    assert_eq!(
        (all.buckets, all.bucket_entries),
        (own.buckets, 2 * n as u64)
    );
    assert_eq!(all.history_bytes, 0);
    // Attribute storage is counted on its own.
    let mut w = base.branch();
    w.set_edge_attr("n00010", "n00071", "k", 1).unwrap();
    let f = w.commit("attribute").storage_footprint(&base);
    assert!(f.attribute_bytes > 0);
    assert_eq!((f.buckets, f.trie_leaves, f.trie_branches), (0, 0, 0));
}

#[test]
fn an_edit_at_a_hub_copies_one_block_and_shares_the_rest() {
    use crate::adjacency::BLOCK;
    let spokes: Vec<String> = (0..1000).map(|i| format!("s{i:04}")).collect();
    for directed in [true, false] {
        let mut g = Graph::new(directed);
        g.add_node("hub").unwrap();
        g.add_nodes(&spokes).unwrap();
        g.add_edges(spokes.iter().map(|s| ("hub", s.as_str(), 1)))
            .unwrap();
        let base = g.commit("star");
        let hub = handle(&base, "hub");
        let blocks = |s: &Snapshot| s.state().entry(hub).unwrap().out.blocks().to_vec();
        assert_eq!(blocks(&base).len(), 1000usize.div_ceil(BLOCK));
        let mut w = base.branch();
        w.set_weight("hub", "s0500", 9).unwrap();
        let st = w.storage_stats();
        let child = w.commit("one reweight");
        // The spoke's one-entry bucket and one block of the hub's: not the hub's 1,000 entries.
        assert_eq!(st.buckets_rebuilt, 2);
        assert!(st.bucket_entries_written <= BLOCK as u64 + 1, "{st:?}");
        let (old, new) = (blocks(&base), blocks(&child));
        let shared = new
            .iter()
            .filter(|b| old.iter().any(|o| o.same_block(b)))
            .count();
        assert_eq!((new.len(), shared), (old.len(), old.len() - 1));
        let f = child.storage_footprint(&base);
        assert_eq!(f.bucket_entries, st.bucket_entries_written);
        assert_eq!(child.weight("hub", "s0500").unwrap(), 9);
        assert_eq!(base.weight("hub", "s0500").unwrap(), 1);
        // Removing the hub's edges one at a time, then the hub, leaves every other version intact.
        let mut w = child.branch();
        w.remove_edges(spokes[..990].iter().map(|s| ("hub", s.as_str())))
            .unwrap();
        let few = w.commit("ten left");
        assert_eq!(few.out_degree("hub").unwrap(), 10);
        assert!(few.state().entry(hub).unwrap().out.blocks().is_empty());
        assert_eq!(child.out_degree("hub").unwrap(), 1000);
        assert_eq!(few.parent().unwrap().to_bytes(), child.to_bytes());
    }
}

/// Deterministic histories whose edits take every adjacency path: hubs of 150 to 300
/// neighbors edited at random positions, single and batch insertions, removals and reweights,
/// removed and restored nodes (a hub among them), attributes and timestamps. Every committed
/// version is returned, the base first.
fn layout_histories(directed: bool) -> Vec<Snapshot> {
    use std::collections::BTreeMap;
    let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ u64::from(directed);
    let mut next = move |n: usize| -> usize {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((state >> 33) % n as u64) as usize
    };
    // Interned in an order unrelated to ID order; ids[0] = "v000" and ids[1] are hubs.
    let ids: Vec<String> = (0..400)
        .map(|i| format!("v{:03}", (i * 7919) % 400))
        .collect();
    let key = |u: usize, v: usize| if directed || u <= v { (u, v) } else { (v, u) };
    let mut edges: BTreeMap<(usize, usize), u64> = BTreeMap::new();
    for hub in 0..4 {
        for _ in 0..150 + 50 * hub {
            let x = 4 + next(396);
            edges.insert(key(hub, x), next(50) as u64);
            if directed && next(2) == 0 {
                edges.insert((x, hub), next(50) as u64);
            }
        }
    }
    for _ in 0..600 {
        let (u, v) = (next(400), next(400));
        edges.insert(key(u, v), 1 + next(1000) as u64);
    }
    let mut g = Graph::new(directed);
    g.add_nodes(&ids).unwrap();
    g.add_edges(
        edges
            .iter()
            .map(|(&(u, v), &w)| (ids[u].as_str(), ids[v].as_str(), w)),
    )
    .unwrap();
    g.set_node_attr(&ids[0], "kind", "hub").unwrap();
    let (a, b) = *edges.keys().next().unwrap();
    g.set_edge_attr(&ids[a], &ids[b], "note", 1.5).unwrap();
    let base = g.commit_at("base", 1_700_000_000_000).unwrap();
    let mut out = vec![base.clone()];
    for branch in 0..3 {
        let mut w = base.branch();
        let mut model = edges.clone();
        let mut present = vec![true; 400];
        for c in 0..4 {
            for _ in 0..40 {
                let hub = next(4);
                match next(6) {
                    0 | 1 => {
                        let x = next(400);
                        let (u, v) = if next(2) == 0 { (hub, x) } else { (x, hub) };
                        if present[u] && present[v] && !model.contains_key(&key(u, v)) {
                            let weight = next(100) as u64;
                            w.add_edge(&ids[u], &ids[v], weight).unwrap();
                            model.insert(key(u, v), weight);
                        }
                    }
                    2 if !model.is_empty() => {
                        let (u, v) = *model.keys().nth(next(model.len())).unwrap();
                        w.remove_edge(&ids[u], &ids[v]).unwrap();
                        model.remove(&(u, v));
                    }
                    3 if !model.is_empty() => {
                        let (u, v) = *model.keys().nth(next(model.len())).unwrap();
                        let weight = next(1 << 20) as u64 * (1 << 40);
                        w.set_weight(&ids[u], &ids[v], weight).unwrap();
                        model.insert((u, v), weight);
                    }
                    4 => {
                        let x = 4 + next(396);
                        if present[x] {
                            w.remove_node(&ids[x]).unwrap();
                            present[x] = false;
                            model.retain(|&(u, v), _| u != x && v != x);
                        }
                    }
                    _ => {
                        let x = 4 + next(396);
                        if !present[x] {
                            w.add_node(&ids[x]).unwrap();
                            present[x] = true;
                        }
                        let batch: Vec<(usize, usize)> = (0..3)
                            .map(|_| key(hub, next(400)))
                            .filter(|&(u, v)| present[u] && present[v])
                            .collect::<std::collections::BTreeSet<_>>()
                            .into_iter()
                            .filter(|k| !model.contains_key(k))
                            .collect();
                        w.add_edges(
                            batch
                                .iter()
                                .map(|&(u, v)| (ids[u].as_str(), ids[v].as_str(), 7)),
                        )
                        .unwrap();
                        model.extend(batch.into_iter().map(|k| (k, 7)));
                    }
                }
            }
            let message = format!("branch {branch}, commit {c}");
            out.push(if c == 3 {
                w.commit(&message)
            } else {
                w.commit_at(&message, 1_700_000_000_000 + c as i64).unwrap()
            });
        }
    }
    // A hub removed, then restored with all its edges in one batch.
    let mut w = base.branch();
    let hub_edges: Vec<(String, String, u64)> = base
        .edges()
        .into_iter()
        .filter(|(u, v, _)| **u == *ids[1] || **v == *ids[1])
        .map(|(u, v, x)| (u.to_string(), v.to_string(), x))
        .collect();
    w.remove_node(&ids[1]).unwrap();
    out.push(w.commit("hub removed"));
    w.add_node(&ids[1]).unwrap();
    w.add_edges(
        hub_edges
            .iter()
            .map(|(u, v, x)| (u.as_str(), v.as_str(), *x)),
    )
    .unwrap();
    out.push(w.commit("hub restored"));
    out
}

/// SHA-256 fingerprints, as hex, of [`layout_histories`]: the content digests, the canonical
/// bytes, the commit IDs, and the results of traversals and of every index, built fresh and
/// advanced from the base version.
fn layout_fingerprints(directed: bool) -> [String; 4] {
    use crate::sha256::{Sha256, hex};
    let versions = layout_histories(directed);
    let base = &versions[0];
    let (source, sink) = ("v000", "v200");
    let mut digests = [Sha256::new(), Sha256::new(), Sha256::new(), Sha256::new()];
    let paths = ShortestPaths::build(base, source).unwrap();
    let scc = directed.then(|| StrongComponents::build(base).unwrap());
    let flow = directed.then(|| MaxFlow::build(base, source, sink).unwrap());
    let dom = directed.then(|| Dominators::build(base, source).unwrap());
    let comps = (!directed).then(|| Components::build(base).unwrap());
    let tri = (!directed).then(|| Triangles::build(base).unwrap());
    let cores = (!directed).then(|| CoreNumbers::build(base).unwrap());
    let forest = (!directed).then(|| SpanningForest::build(base).unwrap());
    for s in &versions {
        digests[0].update(&s.content_digest());
        let mut bytes = Sha256::new();
        bytes.update(&s.to_bytes());
        digests[1].update(&bytes.finish());
        digests[2].update(s.commit_id().as_bytes());
        let mut r = String::new();
        let fresh = ShortestPaths::build(s, source).unwrap();
        let moved = paths.at(s).unwrap();
        r += &format!("{:?}{:?}", fresh.distances(), moved.distances());
        r += &format!("{:?}{:?}", moved.mode(), moved.stats().scanned_edges);
        r += &format!("{:?}{:?}", bfs(s, source).unwrap(), dfs(s, source).unwrap());
        if let (Some(scc), Some(flow)) = (&scc, &flow) {
            let (a, b) = (StrongComponents::build(s).unwrap(), scc.at(s).unwrap());
            r += &format!("{:?}{:?}{:?}", a.components(), b.components(), b.mode());
            let (a, b) = (
                MaxFlow::build(s, source, sink).unwrap(),
                flow.at(s).unwrap(),
            );
            r += &format!(
                "{}{:?}{}{:?}",
                a.value(),
                a.source_side(),
                b.value(),
                b.mode()
            );
        }
        if let Some(dom) = &dom {
            let (a, b) = (Dominators::build(s, source).unwrap(), dom.at(s).unwrap());
            r += &format!("{:?}{:?}{:?}", a.tree(), b.tree(), b.mode());
        }
        if let (Some(comps), Some(tri), Some(cores)) = (&comps, &tri, &cores) {
            let (a, b) = (Components::build(s).unwrap(), comps.at(s).unwrap());
            r += &format!("{:?}{:?}{:?}", a.components(), b.components(), b.mode());
            let (a, b) = (Triangles::build(s).unwrap(), tri.at(s).unwrap());
            r += &format!(
                "{:?}{:?}{:?}",
                a.node_triangles(),
                b.node_triangles(),
                b.mode()
            );
            let (a, b) = (CoreNumbers::build(s).unwrap(), cores.at(s).unwrap());
            r += &format!("{:?}{:?}{:?}", a.core_numbers(), b.core_numbers(), b.mode());
        }
        if let Some(forest) = &forest {
            let (a, b) = (SpanningForest::build(s).unwrap(), forest.at(s).unwrap());
            r += &format!("{:?}{:?}{:?}", a.edges(), b.edges(), b.mode());
        }
        digests[3].update(r.as_bytes());
    }
    digests.map(|d| hex(&d.finish()))
}

#[test]
fn chunked_layout_keeps_bytes_digests_commit_ids_and_index_results() {
    // Fingerprints of `layout_histories` computed by the build before this storage layout
    // (99a03fb, leaves of 32 node entries and flat buckets only): content digests, canonical
    // bytes, commit IDs, and traversal and index results (fresh and advanced). Without the
    // dominator and spanning-forest results, which it lacks, ec08577 gave the same fingerprints.
    let golden = [
        (
            true,
            [
                "9118ef440cb5ed674441092ae5c08f6f28d5befde2f8f73e53cca48acb25a900",
                "e7f43fe520f7fa87c6a6b7d530d753adc89f3f8795dbc25fd5dcbd0ddceb9865",
                "ee376888a2509d81f6192030f556d55606608b0b3c09884d0fb56460c4094d25",
                "36cdd84f24337171555f70ada214765b7483a82597892a3d4004465ec3a73da1",
            ],
        ),
        (
            false,
            [
                "17a54c4ce3006cc576405317efb15605d5208778ff3d10ef5c96de08436d2936",
                "639de2759b804e0d94ed445baae1cf34b15f940503828a00e6e5f11f9334b60c",
                "e504f49cf149478ea4eef4d9b9d3e31ea50d9f2adf189867d6ed5da6c92e93bf",
                "da30ed77b865e74fe9a8fdcbb20dae5a05db70326b6e98ebf96986beda99fc63",
            ],
        ),
    ];
    for (directed, want) in golden {
        assert_eq!(
            layout_fingerprints(directed),
            want.map(String::from),
            "directed = {directed}"
        );
    }
    // The histories take the chunked layout, and every bucket keeps its invariants.
    for directed in [true, false] {
        let mut chunked = 0;
        for s in layout_histories(directed) {
            for (_, entry) in s.state().nodes.iter() {
                for bucket in [&entry.out, &entry.inc] {
                    bucket.check().unwrap();
                    chunked += usize::from(!bucket.blocks().is_empty());
                }
            }
        }
        assert!(chunked >= 4, "directed = {directed}: {chunked}");
    }
}

/// Compares a version with a model: nodes, edges, adjacency in both directions, degrees,
/// lookups and the canonical encoding of a fresh build; checks every bucket's layout.
fn assert_matches_model(
    s: &Snapshot,
    edges: &BTreeMap<(String, String), u64>,
    nodes: &std::collections::BTreeSet<String>,
) {
    let directed = s.is_directed();
    let listed: Vec<String> = s.nodes().iter().map(|n| n.to_string()).collect();
    assert_eq!(listed, nodes.iter().cloned().collect::<Vec<_>>());
    let got: Vec<(String, String, u64)> = s
        .edges()
        .into_iter()
        .map(|(u, v, w)| (u.to_string(), v.to_string(), w))
        .collect();
    let want: Vec<(String, String, u64)> = edges
        .iter()
        .map(|((u, v), &w)| (u.clone(), v.clone(), w))
        .collect();
    assert_eq!(got, want);
    for n in nodes {
        let mut out: Vec<(String, u64)> = Vec::new();
        let mut inc: Vec<(String, u64)> = Vec::new();
        for ((u, v), &w) in edges {
            if u == n {
                out.push((v.clone(), w));
            }
            if v == n && (directed || u != v) {
                if directed {
                    inc.push((u.clone(), w));
                } else {
                    out.push((u.clone(), w));
                }
            }
        }
        out.sort();
        inc.sort();
        if !directed {
            inc = out.clone();
        }
        let as_owned = |v: Vec<(Arc<str>, u64)>| -> Vec<(String, u64)> {
            v.into_iter().map(|(x, w)| (x.to_string(), w)).collect()
        };
        assert_eq!(as_owned(s.neighbors(n).unwrap()), out, "{n}");
        assert_eq!(as_owned(s.predecessors(n).unwrap()), inc, "{n}");
        assert_eq!(s.out_degree(n).unwrap(), out.len());
        assert_eq!(s.in_degree(n).unwrap(), inc.len());
        for (x, w) in &out {
            assert_eq!(s.weight(n, x).unwrap(), *w);
        }
    }
    for (_, entry) in s.state().nodes.iter() {
        entry.out.check().unwrap();
        entry.inc.check().unwrap();
        assert!(directed || entry.inc.is_empty());
    }
    let mut fresh = Graph::new(directed);
    fresh.add_nodes(nodes).unwrap();
    fresh
        .add_edges(edges.iter().map(|((u, v), &w)| (u.as_str(), v.as_str(), w)))
        .unwrap();
    assert_eq!(fresh.commit(s.message()).to_bytes(), s.to_bytes());
}

#[test]
fn high_degree_buckets_match_a_model_through_every_edit_path() {
    use std::collections::BTreeSet;
    // A version tree over three hubs whose degrees move across the flat limit and the block
    // sizes, edited one edge at a time and in batches, with nodes removed and re-added; every
    // version is compared with a model, and every rebuilt parent with its original.
    for directed in [true, false] {
        let mut state = 0xC0FF_EE00u64 ^ u64::from(directed);
        let mut next = move |n: usize| -> usize {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) % n as u64) as usize
        };
        let ids: Vec<String> = (0..300)
            .map(|i| format!("{:03}", (i * 101) % 300))
            .collect();
        let key = |u: &str, v: &str| {
            if directed || u <= v {
                (u.to_string(), v.to_string())
            } else {
                (v.to_string(), u.to_string())
            }
        };
        let mut g = Graph::new(directed);
        g.add_nodes(&ids).unwrap();
        let root = g.commit("nodes");
        type Model = (BTreeMap<(String, String), u64>, BTreeSet<String>);
        let mut versions: Vec<(Snapshot, Model, usize)> =
            vec![(root, (BTreeMap::new(), ids.iter().cloned().collect()), 0)];
        for step in 0..60 {
            let parent = next(versions.len());
            let (snap, (mut edges, mut nodes), _) = versions[parent].clone();
            let mut w = snap.branch();
            for _ in 0..1 + next(12) {
                let hub = &ids[next(3)];
                let pick = |edges: &BTreeMap<(String, String), u64>, k: usize| {
                    edges
                        .keys()
                        .filter(|(u, v)| u == hub || v == hub)
                        .nth(k)
                        .cloned()
                };
                let at_hub = edges.keys().filter(|(u, v)| u == hub || v == hub).count();
                match next(8) {
                    0..=2 => {
                        let mut batch = BTreeMap::new();
                        for _ in 0..1 + next(90) {
                            let x = &ids[next(300)];
                            if !nodes.contains(hub) || !nodes.contains(x) {
                                continue;
                            }
                            let k = if next(2) == 0 {
                                key(hub, x)
                            } else {
                                key(x, hub)
                            };
                            if !edges.contains_key(&k) {
                                batch.insert(k, next(1000) as u64);
                            }
                        }
                        w.add_edges(batch.iter().map(|((u, v), &x)| (u.as_str(), v.as_str(), x)))
                            .unwrap();
                        edges.extend(batch);
                    }
                    3 if at_hub > 0 => {
                        let doomed: BTreeSet<(String, String)> = (0..1 + next(70))
                            .filter_map(|_| pick(&edges, next(at_hub)))
                            .collect();
                        w.remove_edges(doomed.iter().map(|(u, v)| (u.as_str(), v.as_str())))
                            .unwrap();
                        edges.retain(|k, _| !doomed.contains(k));
                    }
                    4 if at_hub > 0 => {
                        let changed: BTreeMap<(String, String), u64> = (0..1 + next(70))
                            .filter_map(|_| {
                                let k = pick(&edges, next(at_hub))?;
                                Some((k, next(1 << 30) as u64 * 3))
                            })
                            .collect();
                        w.set_weights(
                            changed
                                .iter()
                                .map(|((u, v), &x)| (u.as_str(), v.as_str(), x)),
                        )
                        .unwrap();
                        edges.extend(changed);
                    }
                    5 => {
                        let x = &ids[3 + next(297)];
                        if nodes.remove(x) {
                            w.remove_node(x).unwrap();
                            edges.retain(|(u, v), _| u != x && v != x);
                        }
                    }
                    6 => {
                        let x = &ids[next(300)];
                        if nodes.insert(x.clone()) {
                            w.add_node(x).unwrap();
                        }
                    }
                    _ if at_hub > 0 => {
                        let k = pick(&edges, next(at_hub)).unwrap();
                        if next(2) == 0 {
                            w.remove_edge(&k.0, &k.1).unwrap();
                            edges.remove(&k);
                        } else {
                            w.set_weight(&k.0, &k.1, 5).unwrap();
                            edges.insert(k, 5);
                        }
                    }
                    _ => {}
                }
            }
            let snap = w.commit(&format!("step {step}"));
            assert_matches_model(&snap, &edges, &nodes);
            versions.push((snap, (edges, nodes), parent));
        }
        // The hubs took both layouts and spanned several blocks.
        let mut layouts = BTreeSet::new();
        let mut max_degree = 0;
        for (s, _, _) in &versions {
            for h in &ids[..3] {
                let e = s.state().entry(handle(s, h)).unwrap();
                layouts.insert(e.out.blocks().is_empty());
                max_degree = max_degree.max(e.out.len());
            }
        }
        assert_eq!(layouts.len(), 2);
        assert!(max_degree > 2 * crate::adjacency::BLOCK, "{max_degree}");
        // Parents rebuilt by undoing a commit (every bucket path in reverse) equal the originals.
        for (snap, _, parent) in versions.iter().skip(1) {
            let (original, (edges, nodes), _) = &versions[*parent];
            let rebuilt = snap.parent().unwrap();
            assert!(rebuilt.same_version(original));
            assert_matches_model(&rebuilt, edges, nodes);
        }
    }
}

#[test]
fn snapshot_survives_owner_drop_and_metadata_is_released() {
    let (snap, weak_root) = {
        let mut g = Graph::undirected();
        g.add_nodes(["a", "b"]).unwrap();
        let root = g.commit("root");
        let weak_root = meta_weak(&root);
        g.add_edge("a", "b", 5).unwrap();
        let child = g.commit("child");
        drop(g);
        drop(root);
        (child, weak_root)
    };
    // The child keeps the lineage metadata (deltas) alive, not the workspace.
    assert!(weak_root.upgrade().is_some());
    assert_eq!(snap.weight("b", "a").unwrap(), 5);
    let paths = sssp(&snap, "a").unwrap();
    let weak_child = meta_weak(&snap);
    drop(snap);
    // The index keeps its version readable.
    assert_eq!(paths.distance_to("b").unwrap(), Some(5));
    assert!(weak_child.upgrade().is_some());
    drop(paths);
    assert!(weak_child.upgrade().is_none());
    assert!(weak_root.upgrade().is_none());
}

#[test]
fn dropping_a_branch_releases_its_versions_but_not_siblings() {
    let base = tokyo();
    let mut left = base.branch();
    left.add_edge("Fukuoka", "Tokyo", 1).unwrap();
    let l = left.commit("left");
    let mut right = base.branch();
    right.add_edge("Fukuoka", "Nagoya", 1).unwrap();
    let r = right.commit("right");
    let (wl, wr, wb) = (meta_weak(&l), meta_weak(&r), meta_weak(&base));
    drop((left, l));
    assert!(wl.upgrade().is_none());
    assert!(wr.upgrade().is_some());
    drop(base);
    assert!(
        wb.upgrade().is_some(),
        "right still needs its ancestor delta chain"
    );
    assert!(r.has_edge("Fukuoka", "Nagoya"));
    drop((right, r));
    assert!(wb.upgrade().is_none());
}

#[test]
fn deep_history_drops_without_recursion() {
    let mut g = Graph::directed();
    g.add_node("x").unwrap();
    let root = g.commit("root");
    let weak_root = meta_weak(&root);
    drop(root);
    for i in 0..200_000u64 {
        if i % 2 == 0 {
            g.add_node("y").unwrap();
        } else {
            g.remove_node("y").unwrap();
        }
        g.commit("");
    }
    let tip = g.commit("tip");
    assert_eq!(tip.depth(), 200_001);
    drop(g);
    assert!(weak_root.upgrade().is_some());
    drop(tip);
    assert!(weak_root.upgrade().is_none());
}

#[test]
fn a_version_without_history_shares_the_graph_and_releases_the_past() {
    use crate::graph::work;
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("a", "b", 5).unwrap();
    let root = g.commit("root");
    let weak_root = meta_weak(&root);
    let mut paths = sssp(&root, "a").unwrap();
    g.add_edge("b", "c", 5).unwrap();
    let tip = g.commit("tip");
    let cut = tip.without_history();
    assert!(cut.state().nodes.ptr_eq(&tip.state().nodes));
    assert!(std::ptr::eq(cut.message(), tip.message()) && cut.message() == "tip");
    paths = paths.at(&tip).unwrap().at(&cut).unwrap();
    drop((root, tip, g));
    assert!(
        weak_root.upgrade().is_none(),
        "neither the new root nor an index moved to it refers to the past"
    );
    // A thousand further versions keep nothing but the stretch since the last cut, and moving
    // to a version looks at the commits in between only, not at the history before them.
    let weight = |step: u64| 1 + step % 9;
    let (mut now, mut cuts) = (cut.clone(), vec![]);
    for step in 0..1000 {
        let mut g = now.branch();
        g.set_weight("a", "b", weight(step)).unwrap();
        now = g.commit("");
        work::take(&work::PATH_ENTRIES);
        paths = paths.at(&now).unwrap();
        assert_eq!(work::take(&work::PATH_ENTRIES), 1);
        if step % 100 == 99 {
            cuts.push(meta_weak(&now));
            now = now.without_history();
            paths = paths.at(&now).unwrap();
        }
    }
    assert_eq!(
        paths.distance_to("c").unwrap(),
        Some(u128::from(weight(999) + 5))
    );
    assert!(cuts.iter().all(|old| old.upgrade().is_none()));
    // A diff across a cut composes the commits if one side is where the other one started.
    let again = cut.without_history();
    let next = {
        let mut g = again.branch();
        g.set_weight("a", "b", 77).unwrap();
        g.commit("")
    };
    work::take(&work::SORTED_NODE_LISTS);
    for (a, b) in [(&cut, &next), (&next, &cut), (&cut, &again)] {
        assert_eq!(
            diff(a, b).unwrap().len(),
            usize::from(!b.same_version(&again))
        );
    }
    assert_eq!(work::take(&work::SORTED_NODE_LISTS), 0);
    assert_eq!(diff(&next, &now).unwrap().weight_changes.len(), 1);
    assert_ne!(
        work::take(&work::SORTED_NODE_LISTS),
        0,
        "unrelated by commits"
    );
}

#[test]
fn a_cut_off_history_is_not_walked_for_the_versions_after_the_cut() {
    use crate::graph::work::{LINKS_FOLLOWED as LINKS, PATH_ENTRIES, SORTED_NODE_LISTS, take};
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let mut old = g.commit("root");
    for _ in 0..2000 {
        old = g.commit("");
    }
    let one = |_: &Snapshot, _: &str| Ok::<_, Error>(Value::Int(1));
    let local = LocalIndex::build(&old, 1, one).unwrap();
    let ranks = PageRankIndex::build(&old, 0.85, 1e-6).unwrap();
    let cut = old.without_history();
    let mut w = cut.branch();
    let [_, _, later] = [2, 3, 4].map(|weight| {
        w.set_weight("a", "b", weight).unwrap();
        w.commit("after the cut")
    });
    for (target, links) in [(&cut, 0), (&later, 3)] {
        for (a, b) in [(&old, target), (target, &old)] {
            take(&SORTED_NODE_LISTS);
            take(&PATH_ENTRIES);
            take(&LINKS);
            let changes = diff(a, b).unwrap();
            let walked = (take(&LINKS), take(&PATH_ENTRIES));
            assert_eq!(walked, (links, links));
            assert_eq!(take(&SORTED_NODE_LISTS), 0, "composed, not compared");
            assert_eq!(changes.len(), usize::from(links > 0));
            assert_eq!(changes, diff_by_content(a, b).unwrap());
        }
        take(&LINKS);
        let moved = local.at(target, one).unwrap();
        assert_eq!(moved.stats().recomputed, 2 * usize::from(links > 0));
        assert_eq!(take(&LINKS), links);
        let moved = ranks.at(target).unwrap();
        assert_eq!(
            (moved.mode(), moved.stats().pushes),
            (UpdateMode::Incremental, 0)
        );
        assert_eq!(take(&LINKS), links);
    }
    // Two histories without a connection: known at the newer root, whichever side is deeper.
    assert_eq!(common_ancestor(&old, &later), Err(Error::UnrelatedLineage));
    assert!(diff_since_common_ancestor(&later, &old).is_err());
    assert_eq!(take(&LINKS), 3 + 3);
    assert!(!old.is_ancestor_of(&later) && !later.is_ancestor_of(&old));
    assert_eq!(take(&LINKS), 0);
    // Siblings at the end of a long history: their own commits only.
    let (x, y) = (old.branch().commit("x"), old.branch().commit("y"));
    assert!(diff(&x, &y).unwrap().is_empty());
    assert_eq!(common_ancestor(&y, &x), Ok(old.version_id()));
    assert_eq!(take(&LINKS), 2 + 2);
}

#[test]
fn a_merge_keeps_the_version_it_merged_alive_until_it_is_dropped() {
    let base = tokyo();
    let mut side = base.branch();
    side.add_edge("Fukuoka", "Tokyo", 1).unwrap();
    let theirs = side.commit("theirs");
    let (id, weak_theirs) = (theirs.version_id(), meta_weak(&theirs));
    let ours = base.branch().commit("ours");
    let merged = merge(&ours, &theirs, "merge").unwrap();
    drop((side, theirs));
    assert!(
        weak_theirs.upgrade().is_some(),
        "the merge record keeps the merged version's metadata"
    );
    let undone = revert(&merged, id, "undo").unwrap();
    assert!(!undone.has_edge("Fukuoka", "Tokyo"));
    assert!(ours.inner.meta.merged.is_none() && undone.inner.meta.merged.is_none());
    drop((merged, undone));
    assert!(weak_theirs.upgrade().is_none());
}

#[test]
fn storage_footprints_count_merged_histories_once() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let start = g.commit("start");
    let history = |s: &Snapshot, base: &Snapshot| s.storage_footprint(base).history_bytes;
    // A version merged into the base already, and one more commit on the same branch.
    let mut early = start.branch();
    let first = early.commit(&"f".repeat(1000));
    let base = merge(&start, &first, "").unwrap();
    let plain = history(&base.branch().commit(""), &base);
    // The side branch goes on from the merged version: 3 more commits with large messages.
    let mut side = first.branch();
    let sides = [2000, 3000, 4000].map(|n| {
        side.add_node(&n.to_string()).unwrap();
        side.commit(&"s".repeat(n))
    });
    let costs = [&sides[0], &sides[1], &sides[2]].map(|s| history(s, &first));
    assert!(costs[0] > 2000 && costs[2] > costs[1] + 4000);
    // One merge keeps the first two of them, the next one the third, and a merge of an old
    // version nothing new.
    let one = merge(&base, &sides[1], "").unwrap();
    let delta = history(&one, &base) - costs[1];
    assert!((plain..plain + 200).contains(&delta), "{delta}");
    let two = merge(&one, &sides[2], "").unwrap();
    let three = merge(&two, &sides[0], "").unwrap();
    let all = costs[2] + 3 * plain;
    let kept = history(&three, &base);
    assert!((all..all + 3 * 200).contains(&kept), "{kept}, {all}");
    assert_eq!(history(&three, &two), plain);
    // Not an ancestor: nothing is attributed to the history.
    assert_eq!(history(&sides[2], &base), 0);
}

#[test]
fn finding_a_merged_commit_visits_each_newer_version_once() {
    use crate::graph::work;
    use crate::version::{VERSIONS_SEARCHED, contained};
    // Two branches that merge into each other after every commit: without deduplication the
    // paths through them multiply with every round.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let base = g.commit("base");
    let (mut left, mut right) = (base.clone(), base.clone());
    let mut all = vec![base];
    for i in 0..12i64 {
        let mut l = left.branch();
        l.set_node_attr("a", "k", i).unwrap();
        let l = l.commit("left");
        let mut r = right.branch();
        r.set_node_attr("b", "k", i).unwrap();
        let r = r.commit("right");
        left = merge(&l, &r, "right into left").unwrap();
        right = merge(&r, &l, "left into right").unwrap();
        all.extend([l, r, left.clone(), right.clone()]);
    }
    let seq = |s: &Snapshot| s.inner.meta.seq;
    for v in &all {
        work::take(&VERSIONS_SEARCHED);
        let found = contained(left.meta(), v.version_id()).map(|m| m.id());
        let visited = work::take(&VERSIONS_SEARCHED);
        // Every version except the last merge into the right branch is in the left one's history.
        let expected = !v.same_version(&right);
        assert_eq!(found.is_some(), expected, "{:?}", v.version_id());
        assert_eq!(found.unwrap_or(v.version_id()), v.version_id());
        let newer = all.iter().filter(|x| seq(x) >= seq(v)).count();
        assert!(
            visited <= newer && (visited > 0) == expected,
            "{visited} visits for {newer} versions at least as new"
        );
    }
    work::take(&VERSIONS_SEARCHED);
    assert!(contained(left.meta(), all[0].version_id()).is_some());
    assert_eq!(work::take(&VERSIONS_SEARCHED), all.len() - 1);
}

#[test]
fn failed_edits_leave_state_and_pending_changes_untouched() {
    let base = tokyo();
    let mut g = base.branch();
    g.set_weight("Tokyo", "Osaka", 7).unwrap();
    let before_nodes = g.node_count();
    let before_edges = g.edge_count();
    let errs = [
        g.add_node("").unwrap_err(),
        g.add_node("Tokyo").unwrap_err(),
        g.add_edge("Tokyo", "Nagoya", 1).unwrap_err(),
        g.add_edge("Tokyo", "Kyoto", 1).unwrap_err(),
        g.remove_edge("Osaka", "Tokyo").unwrap_err(),
        g.set_weight("Fukuoka", "Tokyo", 1).unwrap_err(),
        g.remove_node("Kyoto").unwrap_err(),
        g.add_nodes(["Kyoto", "Nara", "Kyoto"]).unwrap_err(),
        g.add_nodes(["Kyoto", "Osaka"]).unwrap_err(),
        g.add_edges([("Tokyo", "Fukuoka", 1), ("Tokyo", "Fukuoka", 2)])
            .unwrap_err(),
        g.add_edges([("Tokyo", "Fukuoka", 1), ("Nagoya", "Kyoto", 2)])
            .unwrap_err(),
        g.add_edges([("Fukuoka", "Tokyo", 1), ("Tokyo", "Nagoya", 2)])
            .unwrap_err(),
    ];
    let kinds: Vec<ErrorKind> = errs.iter().map(Error::kind).collect();
    use ErrorKind::*;
    assert_eq!(
        kinds,
        vec![
            InvalidValue,
            InvalidValue,
            InvalidValue,
            NotFound,
            NotFound,
            NotFound,
            NotFound,
            InvalidValue,
            InvalidValue,
            InvalidValue,
            NotFound,
            InvalidValue
        ]
    );
    assert_eq!(g.node_count(), before_nodes);
    assert_eq!(g.edge_count(), before_edges);
    assert!(!g.has_node("Kyoto") && !g.has_node("Nara"));
    assert!(!g.has_edge("Tokyo", "Fukuoka") && !g.has_edge("Fukuoka", "Tokyo"));
    let snap = g.commit("only the reweight");
    let d = diff(&base, &snap).unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(
        d.weight_changes,
        vec![("Tokyo".into(), "Osaka".into(), 9, 7)]
    );
    // The pending set held exactly one normalized change.
    assert_eq!(snap.meta().delta.edges.len(), 1);
    assert!(snap.meta().delta.nodes.is_empty());
}

#[test]
fn batch_removals_and_reweights_are_atomic_and_report_the_first_error_in_input_order() {
    let base = tokyo();
    let mut g = base.branch();
    let errs = [
        g.remove_nodes(["Osaka", "Kyoto", "Osaka"]).unwrap_err(),
        g.remove_nodes(["Osaka", "Osaka", "Kyoto"]).unwrap_err(),
        g.remove_edges([("Tokyo", "Osaka"), ("Osaka", "Tokyo")])
            .unwrap_err(),
        g.remove_edges([("Tokyo", "Osaka"), ("Tokyo", "Osaka"), ("Kyoto", "Tokyo")])
            .unwrap_err(),
        g.set_weights([("Tokyo", "Osaka", 1), ("Tokyo", "Kyoto", 1)])
            .unwrap_err(),
        g.set_weights([("Tokyo", "Osaka", 1), ("Tokyo", "Osaka", 2)])
            .unwrap_err(),
    ];
    assert_eq!(
        errs,
        [
            Error::NodeNotFound("Kyoto".into()),
            Error::DuplicateNode("Osaka".into()),
            Error::EdgeNotFound("Osaka".into(), "Tokyo".into()),
            Error::DuplicateEdge("Tokyo".into(), "Osaka".into()),
            Error::NodeNotFound("Kyoto".into()),
            Error::DuplicateEdge("Tokyo".into(), "Osaka".into()),
        ]
    );
    let untouched = g.commit("failed batches only");
    assert!(diff(&base, &untouched).unwrap().is_empty());
    assert!(untouched.meta().delta.edges.is_empty() && untouched.meta().delta.nodes.is_empty());

    g.set_weights([("Tokyo", "Osaka", 1), ("Nagoya", "Osaka", 5)])
        .unwrap();
    g.remove_edges([("Tokyo", "Nagoya")]).unwrap();
    g.remove_nodes(["Fukuoka"]).unwrap();
    let s = g.commit("batch edits");
    assert_eq!((s.node_count(), s.edge_count()), (3, 2));
    let d = diff(&base, &s).unwrap();
    assert_eq!(d.removed_nodes, vec![Arc::<str>::from("Fukuoka")]);
    assert_eq!(
        d.removed_edges,
        vec![
            ("Osaka".into(), "Fukuoka".into(), 4),
            ("Tokyo".into(), "Nagoya".into(), 3)
        ]
    );
    assert_eq!(
        d.weight_changes,
        vec![
            ("Nagoya".into(), "Osaka".into(), 2, 5),
            ("Tokyo".into(), "Osaka".into(), 9, 1)
        ]
    );

    let mut u = Graph::undirected();
    u.add_nodes(["a", "b"]).unwrap();
    u.add_edge("a", "b", 1).unwrap();
    assert_eq!(
        u.remove_edges([("a", "b"), ("b", "a")]).unwrap_err(),
        Error::DuplicateEdge("b".into(), "a".into())
    );
    u.set_weights([("b", "a", 4)]).unwrap();
    assert_eq!(u.commit("").weight("a", "b").unwrap(), 4);
}

#[test]
fn rejected_attributed_nodes_take_no_handle() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let base = g.commit("base");
    let mut w = base.branch();
    w.set_node_attr("a", "kept", 1).unwrap();
    let interned = w.lineage.symbols.len();
    let mut deep = Value::Int(0);
    for _ in 0..=MAX_VALUE_DEPTH {
        deep = Value::from(vec![deep]);
    }
    let one = Value::Int(1);
    let invalid = |r: Result<()>| matches!(r, Err(Error::InvalidArgument(_)));
    assert!(invalid(w.add_node_with_attrs("n1", [("x", Value::Null)])));
    assert!(invalid(w.add_node_with_attrs("n2", [("x", deep)])));
    assert_eq!(
        w.add_node_with_attrs("n3", [("k", one.clone()), ("k", Value::Int(2))]),
        Err(Error::DuplicateAttribute {
            target: AttrTarget::Node("n3".into()),
            key: "k".into()
        })
    );
    assert_eq!(
        w.add_node_with_attrs("", [("k", one.clone())]),
        Err(Error::EmptyNodeId)
    );
    assert_eq!(
        w.add_node_with_attrs("a", [("k", one.clone())]),
        Err(Error::NodeExists("a".into()))
    );
    assert_eq!(w.lineage.symbols.len(), interned);
    assert!(
        ["n1", "n2", "n3"]
            .iter()
            .all(|n| w.lineage.symbols.lookup(n).is_none())
    );
    w.add_node_with_attrs("ok", [("k", one)]).unwrap();
    assert_eq!(w.lineage.symbols.lookup("ok"), Some(interned as Handle));
    let tip = w.commit("tip");
    assert_eq!((tip.state().bound, tip.node_count()), (3, 3));
    assert_eq!(diff(&base, &tip).unwrap().len(), 3);
}

#[test]
fn edge_attribute_batches_rebuild_each_owner_bucket_once() {
    use crate::graph::work::{EDGE_ATTR_ENTRIES_WRITTEN as WRITTEN, take};
    let k = 300usize;
    for directed in [true, false] {
        // The hub is interned first, so it owns every edge (smallest handle) though its ID sorts
        // last, and the leaves are interned in reverse ID order.
        let leaves: Vec<String> = (0..k).rev().map(|i| format!("leaf{i:03}")).collect();
        let mut g = Graph::new(directed);
        g.add_node("zhub").unwrap();
        g.add_nodes(&leaves).unwrap();
        g.add_edges(leaves.iter().map(|l| ("zhub", l.as_str(), 1)))
            .unwrap();
        let base = g.commit("star");
        take(&WRITTEN);
        let mut w = base.branch();
        w.set_edge_attrs(
            leaves
                .iter()
                .enumerate()
                .map(|(i, l)| ("zhub", l.as_str(), "k", Value::Int(i as i64))),
        )
        .unwrap();
        assert_eq!(take(&WRITTEN), k, "one rebuild of the hub's bucket");
        let a = w.commit("attributed");
        assert_eq!(diff(&base, &a).unwrap().edge_attr_changes.len(), k);
        let bytes = a.to_bytes();
        let decoded = Snapshot::from_bytes(&bytes).unwrap();
        assert_eq!(take(&WRITTEN), k, "decoding rebuilds it once too");
        assert_eq!(decoded.to_bytes(), bytes);
        // Changing half of the maps rebuilds the bucket once and shares the other maps.
        let mut w = a.branch();
        fn named(directed: bool, l: &str) -> (&str, &str) {
            if directed { ("zhub", l) } else { (l, "zhub") }
        }
        w.set_edge_attrs(leaves.iter().step_by(2).map(|l| {
            let (p, q) = named(directed, l);
            (p, q, "k", Value::Int(-1))
        }))
        .unwrap();
        assert_eq!(take(&WRITTEN), k);
        let b = w.commit("half");
        assert_eq!(diff(&a, &b).unwrap().edge_attr_changes.len(), k / 2);
        let (x, y) = (&leaves[0], &leaves[1]);
        assert!(!Arc::ptr_eq(
            &a.edge_attrs("zhub", x).unwrap(),
            &b.edge_attrs("zhub", x).unwrap()
        ));
        assert!(Arc::ptr_eq(
            &a.edge_attrs("zhub", y).unwrap(),
            &b.edge_attrs("zhub", y).unwrap()
        ));
        // Removing every attribute, every edge or the hub empties the bucket in one step.
        let mut w = a.branch();
        w.remove_edge_attrs(leaves.iter().map(|l| ("zhub", l.as_str(), "k")))
            .unwrap();
        let mut v = a.branch();
        v.remove_edges(leaves.iter().map(|l| ("zhub", l.as_str())))
            .unwrap();
        let mut u = a.branch();
        u.remove_node("zhub").unwrap();
        assert_eq!(take(&WRITTEN), 0);
        for s in [w.commit(""), v.commit(""), u.commit("")] {
            assert!(!s.has_attributes());
            assert_eq!(diff(&a, &s).unwrap().edge_attr_changes.len(), k);
        }
        assert_eq!(diff(&a, &u.head().unwrap()).unwrap().removed_edges.len(), k);
    }
}

/// Edges and weights changed in one batch, and nodes removed in one, rebuild every bucket of a
/// remaining node once, whatever the number of changes at it.
#[test]
fn batches_at_a_hub_rebuild_its_buckets_once() {
    use crate::graph::work::{EDGE_ATTR_ENTRIES_WRITTEN as WRITTEN, take};
    let n = 1000usize;
    for (directed, multi) in [(true, false), (false, false), (true, true), (false, true)] {
        let ids: Vec<String> = (0..=n).map(|i| format!("leaf{i:04}")).collect();
        let mut g = if multi {
            Graph::new_multi(directed)
        } else {
            Graph::new(directed)
        };
        g.add_node("hub").unwrap();
        g.add_nodes(&ids).unwrap();
        // A star with a path through its leaves, every edge with attributes.
        let spokes = ids.iter().map(|x| ("hub", x.as_str(), 3));
        let path = ids.windows(2).map(|x| (x[0].as_str(), x[1].as_str(), 1));
        let edges: Vec<(&str, &str, u64)> = spokes.chain(path).collect();
        let k = [("k", Value::Int(1))];
        if multi {
            g.add_parallel_edges(
                edges
                    .iter()
                    .map(|&(u, v, w)| (u, v, Some("e"), w, k.clone())),
            )
            .unwrap();
        } else {
            g.add_edges(edges.iter().copied()).unwrap();
            g.set_edge_attrs(edges.iter().map(|&(u, v, _)| (u, v, "k", Value::Int(1))))
                .unwrap();
        }
        let base = g.commit("base");
        let written = |w: &Graph| {
            let s = w.storage_stats();
            (s.buckets_rebuilt, s.bucket_entries_written)
        };
        take(&WRITTEN);
        let mut w = base.branch();
        w.remove_nodes(&ids[1..]).unwrap();
        // The hub keeps its edge to the first leaf, which loses the edge to the second one.
        assert_eq!(take(&WRITTEN), 1);
        assert_eq!(written(&w), if directed { (2, 1) } else { (2, 2) });
        let tip = w.commit("pruned");
        assert_eq!((tip.node_count(), tip.edge_count()), (2, 1));
        let removed = diff(&base, &tip).unwrap();
        assert_eq!(
            (removed.removed_nodes.len(), removed.removed_edges.len()),
            (n, 2 * n)
        );
        assert_eq!(removed.edge_attr_changes.len(), 2 * n);
        let mut back = tip.branch();
        back.apply_diff(&removed.inverse()).unwrap();
        assert_eq!(back.commit("base").to_bytes(), base.to_bytes());
        assert_eq!(tip.parent().unwrap().to_bytes(), base.to_bytes());
        if multi {
            continue;
        }
        // Half of the spokes: the hub's bucket once (its remaining entries), each leaf's once.
        let half = || ids.iter().step_by(2).map(|x| ("hub", x.as_str()));
        let leaves = half().count() as u64;
        let mut w = base.branch();
        w.remove_edges(half()).unwrap();
        let (rebuilt, entries) = written(&w);
        assert_eq!(rebuilt, leaves + 1);
        assert!(entries <= n as u64 + 2 * leaves, "{entries}");
        let mut w = base.branch();
        w.set_weights(half().map(|(u, v)| (u, v, 9))).unwrap();
        let (rebuilt, entries) = written(&w);
        assert_eq!(rebuilt, leaves + 1);
        assert!(entries <= n as u64 + 1 + 3 * leaves, "{entries}");
    }
}

#[test]
fn removed_node_batches_match_a_model() {
    use std::collections::BTreeSet;
    let mut rng = 3;
    for round in 0..60 {
        let directed = round % 2 == 0;
        let ids: Vec<String> = (0..12).map(|i| format!("{:02}", i * 5 % 12)).collect();
        let mut g = Graph::new(directed);
        g.add_nodes(&ids).unwrap();
        let mut edges = BTreeMap::new();
        for _ in 0..50 {
            let (u, v) = (
                splitmix(&mut rng) as usize % 12,
                splitmix(&mut rng) as usize % 12,
            );
            let (u, v) = if directed || ids[u] <= ids[v] {
                (u, v)
            } else {
                (v, u)
            };
            edges.insert((ids[u].clone(), ids[v].clone()), splitmix(&mut rng) % 9);
        }
        g.add_edges(edges.iter().map(|((u, v), &w)| (u.as_str(), v.as_str(), w)))
            .unwrap();
        let base = g.commit("base");
        let doomed: BTreeSet<String> = (0..1 + splitmix(&mut rng) % 8)
            .map(|_| ids[splitmix(&mut rng) as usize % 12].clone())
            .collect();
        let nodes: BTreeSet<String> = ids
            .iter()
            .filter(|n| !doomed.contains(*n))
            .cloned()
            .collect();
        g.remove_nodes(doomed.iter().rev()).unwrap();
        let tip = g.commit("fewer nodes");
        let mut left = edges.clone();
        left.retain(|(u, v), _| nodes.contains(u) && nodes.contains(v));
        assert_matches_model(&tip, &left, &nodes);
        assert_eq!(
            diff(&base, &tip).unwrap().removed_edges.len(),
            edges.len() - left.len()
        );
        assert_matches_model(
            &tip.parent().unwrap(),
            &edges,
            &ids.iter().cloned().collect(),
        );
    }
}

#[test]
fn rebuilding_an_ancestor_rebuilds_each_bucket_once() {
    use crate::graph::work::{EDGE_ATTR_ENTRIES_WRITTEN as WRITTEN, take};
    let k = 200usize;
    for directed in [true, false] {
        let leaves: Vec<String> = (0..k).map(|i| format!("leaf{i:03}")).collect();
        let mut g = Graph::new(directed);
        g.add_nodes(["hub", "x", "y"]).unwrap();
        g.add_nodes(&leaves).unwrap();
        g.add_edges(leaves.iter().map(|l| ("hub", l.as_str(), 1)))
            .unwrap();
        g.add_edges([("hub", "hub", 7), ("x", "y", 2)]).unwrap();
        g.set_edge_attrs(
            leaves
                .iter()
                .map(|l| ("hub", l.as_str(), "k", Value::Int(1))),
        )
        .unwrap();
        let base = g.commit("attributed star");
        let mut w = base.branch();
        w.remove_node("hub").unwrap();
        let tip = w.commit("hub removed");
        take(&WRITTEN);
        let (rebuilt, stats) = tip.rewind_counted(&base.inner.meta);
        // The hub's out bucket (and in bucket, for the directed loop) once each, plus one
        // insertion into every leaf's bucket; the hub's attribute bucket once.
        let (rebuilds, written) = if directed {
            (k + 2, 2 * k + 2)
        } else {
            (k + 1, 2 * k + 1)
        };
        assert_eq!(
            (stats.buckets_rebuilt, stats.bucket_entries_written),
            (rebuilds as u64, written as u64)
        );
        assert_eq!(take(&WRITTEN), k);
        assert_eq!(rebuilt.to_bytes(), base.to_bytes());
        assert!(rebuilt.same_version(&base));
        // Buckets the commit did not touch stay shared with the descendant.
        let x = handle(&tip, "x");
        let out = |s: &Snapshot| s.state().entry(x).unwrap().out.clone();
        assert!(out(&rebuilt).same_allocation(&out(&tip)));
        // One reweighted edge at the hub: its two buckets, once each.
        let mut w = base.branch();
        w.set_weight("hub", "leaf000", 9).unwrap();
        let tip = w.commit("reweighted");
        let (rebuilt, stats) = tip.rewind_counted(&base.inner.meta);
        assert_eq!(stats.buckets_rebuilt, 2);
        assert_eq!(rebuilt.to_bytes(), base.to_bytes());
    }
}

/// From a descendant, an ancestor or a version on another branch, whatever was changed on the way.
#[test]
fn any_version_is_rebuilt_from_any_other_one_of_its_history() {
    let ids = ["a", "b", "c", "d", "e"];
    let mut rng = 461;
    for round in 0..12 {
        let (directed, multi) = (round % 2 == 0, round % 3 == 2);
        let mut g = if multi {
            Graph::new_multi(directed)
        } else {
            Graph::new(directed)
        };
        g.add_nodes(&ids[..3]).unwrap();
        let mut versions = vec![g.commit("root")];
        for i in 0..24 {
            let mut draw = |n: usize| splitmix(&mut rng) as usize % n;
            let mut w = versions[draw(versions.len())].branch();
            for _ in 0..1 + draw(4) {
                let (u, v, x) = (ids[draw(5)], ids[draw(5)], draw(5));
                let _ = match draw(9) {
                    0 => w.add_node(u),
                    1 => w.remove_node(u),
                    2..5 if multi => {
                        let attrs = [("k", Value::Int(x as i64))];
                        w.add_parallel_edge(u, v, None, x as u64, attrs).map(drop)
                    }
                    2..5 => w.add_edge(u, v, x as u64),
                    5 if multi => w.remove_parallel_edge(u, v, "0"),
                    5 => w.remove_edge(u, v),
                    6 => w.set_weight(u, v, x as u64),
                    7 => w.set_edge_attr(u, v, "k", x as i64),
                    _ => w.set_node_attr(u, "k", x as i64),
                };
            }
            if draw(3) == 0 {
                // A handle that the versions on other branches do not reach.
                w.add_node(&format!("new {i}")).unwrap();
            }
            versions.push(w.commit(&i.to_string()));
        }
        let state = |s: &Snapshot| {
            let g = s.state();
            (g.bound, g.weight_bound, s.node_count(), s.edge_count())
        };
        for from in &versions {
            for to in &versions {
                let rebuilt = from.rewind(&to.inner.meta);
                assert!(rebuilt.same_version(to));
                assert_eq!(rebuilt.to_bytes(), to.to_bytes(), "round {round}");
                assert_eq!(state(&rebuilt), state(to), "round {round}");
            }
        }
    }
}

#[test]
fn sparse_node_insertions_into_an_empty_version_build_no_dense_array() {
    use crate::graph::work::{DENSE_NODE_SLOTS as SLOTS, take};
    let n = 50_000usize;
    let ids: Vec<String> = (0..n).map(|i| format!("n{i:05}")).collect();
    let root = Graph::directed().commit("empty");
    take(&SLOTS);
    // A dense initial import keeps the bottom-up build.
    let mut sibling = root.branch();
    sibling.add_nodes(&ids).unwrap();
    assert_eq!(take(&SLOTS), n);
    let full = sibling.commit("full");
    // A sibling adding one node gets handle `n`: path copying, no `n`-slot array.
    let mut w = root.branch();
    w.add_node("one").unwrap();
    assert_eq!(take(&SLOTS), 0);
    assert!(w.storage_stats().trie_nodes_created <= 8);
    let one = w.commit("one");
    assert_eq!((one.node_count(), one.state().bound), (1, n + 1));
    assert!(one.has_node("one") && !one.has_node(&ids[0]));
    // Removing every node and adding one back builds a one-slot array, not a bound-sized one.
    let mut w = full.branch();
    w.remove_nodes(&ids).unwrap();
    w.add_node(&ids[0]).unwrap();
    assert_eq!(take(&SLOTS), 1);
    w.add_node(&ids[n - 1]).unwrap();
    assert_eq!(take(&SLOTS), 0);
    let two = w.commit("two");
    assert_eq!(
        two.nodes(),
        [&ids[0], &ids[n - 1]].map(|s| Arc::<str>::from(s.as_str()))
    );
    assert_eq!(diff(&full, &two).unwrap().removed_nodes.len(), n - 2);
}

/// Interns `n` IDs in the lineage of `s` on a branch that is dropped at once.
fn intern_elsewhere(s: &Snapshot, n: usize) {
    let mut sibling = s.branch();
    sibling
        .add_nodes((0..n).map(|i| format!("{:05}", i * 7919 % 100_003)))
        .unwrap();
}

#[test]
fn static_work_grows_with_isolates_even_without_edges() {
    use crate::graph::work::{BUCKET_VIEWS, HANDLE_SLOTS, INDEX_SLOTS, SORTED_NODE_LISTS, take};

    let mut g = Graph::undirected();
    g.add_node("root").unwrap();
    let root = g.commit("");
    // Leave a gap so the dense arrays and the node scans have different sizes.
    root.branch().add_nodes(["x", "y", "z"]).unwrap();
    for (start, n) in [(1, 1), (1, 2), (2, 64)] {
        g.add_nodes((start..n).rev().map(|i| format!("i{i}")))
            .unwrap();
        let s = g.commit("");
        let bound = if n == 1 { 1 } else { n + 3 };
        take(&BUCKET_VIEWS);
        assert!(minimum_spanning_forest(&s).unwrap().is_empty());
        assert_eq!((take(&BUCKET_VIEWS), take(&HANDLE_SLOTS)), (n, bound));
        assert!(dominator_tree(&s, "root").unwrap().is_empty());
        assert_eq!((take(&BUCKET_VIEWS), take(&HANDLE_SLOTS)), (1, bound));

        take(&SORTED_NODE_LISTS);
        take(&INDEX_SLOTS);
        let pr = pagerank(&s, PageRankOptions::new()).unwrap();
        assert_eq!((pr.iterations(), pr.scores().len()), (1, n));
        assert_eq!((take(&SORTED_NODE_LISTS), take(&INDEX_SLOTS)), (1, bound));
        let lp = label_propagation(&s, 10);
        assert_eq!((lp.iterations(), lp.labels().len()), (1, n));
        assert_eq!((take(&SORTED_NODE_LISTS), take(&INDEX_SLOTS)), (1, bound));
    }
}

#[test]
fn warm_ranks_still_order_shuffled_isolates_on_each_build() {
    use crate::graph::work::{RANK_COMPARISONS, RANK_SLOTS, take};
    for mut g in [Graph::directed(), Graph::undirected()] {
        let mut ids: Vec<_> = shuffled(&mut 42, 64)
            .into_iter()
            .map(|i| format!("z{i}"))
            .collect();
        g.add_nodes(&ids).unwrap();
        let s = g.commit("");
        let mut sibling = s.branch();
        sibling.add_nodes((0..4096).map(|i| i.to_string())).unwrap();
        let larger = sibling.commit("");
        assert_eq!(larger.tie_ranks(true).unwrap().len(), 4096 + ids.len());
        ids.sort();
        let names = s.names();
        assert!(s.nodes_by_id().iter().map(|&h| names.get(h)).eq(&ids));
        take(&RANK_SLOTS);
        for _ in 0..2 {
            take(&RANK_COMPARISONS);
            if s.is_directed() {
                assert_eq!(strong_components(&s).unwrap().component_count(), ids.len());
            } else {
                assert_eq!(core_numbers(&s).unwrap().degeneracy(), 0);
            }
            assert!(take(&RANK_COMPARISONS) > ids.len());
            assert_eq!(take(&RANK_SLOTS), 0);
        }
    }
}

#[test]
fn encoding_searches_for_both_endpoints_but_digest_uses_names() {
    use crate::graph::work::{ENDPOINT_SEARCHES, take};
    for n in [4, 64] {
        let mut g = Graph::directed();
        let ids: Vec<_> = (0..n).map(|i| i.to_string()).collect();
        g.add_nodes(&ids).unwrap();
        g.add_edges(ids.iter().flat_map(|u| ids.iter().map(move |v| (u, v, 1))))
            .unwrap();
        let s = g.commit("");
        take(&ENDPOINT_SEARCHES);
        let bytes = s.to_bytes();
        assert_eq!(take(&ENDPOINT_SEARCHES), 2 * n * n);
        let decoded = Snapshot::from_bytes(&bytes).unwrap();
        assert_eq!(decoded.edges(), s.edges());
        assert_eq!(decoded.content_digest(), s.content_digest());
        assert_eq!(take(&ENDPOINT_SEARCHES), 0);
        assert_eq!(decoded.to_bytes(), bytes);
    }
}

#[test]
fn a_batch_of_edges_fails_at_the_first_wrong_edge_as_it_was_given() {
    const IDS: [&str; 6] = ["a", "b", "c", "d", "e", "gone"];
    let mut state = 7u64;
    let mut below = |n: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (state >> 33) % n
    };
    let (mut done, mut refused) = (0, [0; 4]);
    for round in 0..3000 {
        let directed = round % 2 == 0;
        let key = |(u, v): (&'static str, &'static str)| {
            if directed || u <= v { (u, v) } else { (v, u) }
        };
        let mut pair = || (IDS[below(6) as usize], IDS[below(6) as usize]);
        let mut model = BTreeSet::new();
        let mut g = Graph::new(directed);
        g.add_nodes(&IDS[..5]).unwrap();
        // Every fifth graph has no edges.
        for _ in 0..(round % 5) * 4 {
            let (u, v) = pair();
            if u != "gone" && v != "gone" && model.insert(key((u, v))) {
                g.add_edge(u, v, 1).unwrap();
            }
        }
        let base = g.commit("base");
        let batch: Vec<_> = (0..round % 4 + 1).map(|_| pair()).collect();
        for adds in [true, false] {
            let mut seen = BTreeSet::new();
            let expected = batch.iter().try_for_each(|&(u, v)| {
                if let Some(end) = [u, v].into_iter().find(|&end| end == "gone") {
                    refused[0] += 1;
                    return Err(Error::NodeNotFound(end.into()));
                }
                if model.contains(&key((u, v))) == adds {
                    let error = if adds {
                        Error::EdgeExists
                    } else {
                        Error::EdgeNotFound
                    };
                    refused[1 + usize::from(adds)] += 1;
                    return Err(error(u.into(), v.into()));
                }
                if !seen.insert(key((u, v))) {
                    refused[3] += 1;
                    return Err(Error::DuplicateEdge(u.into(), v.into()));
                }
                Ok(())
            });
            let weighted = batch.iter().map(|&(u, v)| (u, v, 2));
            let mut h = base.branch();
            if adds {
                assert_eq!(h.add_edges(weighted), expected, "{batch:?}");
            } else {
                assert_eq!(h.set_weights(weighted), expected, "{batch:?}");
                assert_eq!(h.remove_edges(batch.iter().copied()), expected, "{batch:?}");
            }
            let changed = if expected.is_ok() { batch.len() } else { 0 };
            done += changed;
            let count = if adds {
                model.len() + changed
            } else {
                model.len() - changed
            };
            assert_eq!(h.edge_count(), count);
        }
    }
    assert!(
        done > 100 && refused.iter().all(|&n| n > 100),
        "{done} {refused:?}"
    );
}

#[test]
fn add_edges_reports_the_first_duplicate_or_missing_endpoint() {
    for (mut g, v) in [(Graph::directed(), "a"), (Graph::undirected(), "b")] {
        g.add_nodes(["a", "b"]).unwrap();
        let edge = ("a", v, 1);
        let reverse = (v, "a", 1);
        let missing = ("a", "gone", 1);
        assert_eq!(
            g.add_edges([edge, reverse, missing]),
            Err(Error::DuplicateEdge(v.into(), "a".into()))
        );
        assert_eq!(
            g.add_edges([missing, edge, reverse]),
            Err(Error::NodeNotFound("gone".into()))
        );
        assert_eq!(g.edge_count(), 0);
    }
}

#[test]
fn removing_the_last_arc_replaces_both_buckets_with_shared_empty_arrays() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let mut w = g.commit("").branch();
    w.remove_edge("a", "b").unwrap();
    let stats = w.storage_stats();
    assert_eq!(
        (stats.buckets_rebuilt, stats.bucket_entries_written),
        (2, 0)
    );
    let s = w.commit("");
    assert!(
        s.state()
            .entry(handle(&s, "a"))
            .unwrap()
            .out
            .is_shared_empty()
    );
    assert!(
        s.state()
            .entry(handle(&s, "b"))
            .unwrap()
            .inc
            .is_shared_empty()
    );
}

#[test]
fn loops_count_once_for_triangle_orientation_but_not_for_clustering() {
    for (node, entries, scans) in [(None, 4, 4), (Some("a"), 5, 5), (Some("c"), 5, 6)] {
        let mut g = Graph::undirected();
        g.add_nodes(["a", "b", "c"]).unwrap();
        g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
        if let Some(id) = node {
            g.add_edge(id, id, 1).unwrap();
        }
        let s = g.commit("");
        assert_eq!(connectivity(&s).unwrap().stats().scanned_edges, entries);
        let t = triangles(&s).unwrap();
        assert_eq!(t.stats().scanned_edges, scans);
        assert_eq!(t.triangle_count(), 0);
        g.add_edge("a", "c", 1).unwrap();
        let closed = triangles(&g.commit("")).unwrap();
        assert_eq!(closed.clustering(node.unwrap_or("a")).unwrap(), 1.0);
    }
}

#[test]
fn ordering_neighbors_ranks_no_handles_that_other_branches_interned() {
    use crate::graph::work::{RANK_SLOTS, take};
    let mut g = Graph::directed();
    g.add_nodes(["b", "a"]).unwrap();
    let base = g.commit("two nodes");
    intern_elsewhere(&base, 5000);
    take(&RANK_SLOTS);
    let mut w = base.branch();
    w.add_edges([("a", "b", 1)]).unwrap();
    assert_eq!(take(&RANK_SLOTS), 2);
    // The table serves every later computation on versions of these two nodes.
    let s = w.commit("one edge");
    w.remove_edge("a", "b").unwrap();
    w.add_edges([("a", "b", 2), ("b", "b", 3)]).unwrap();
    assert_eq!(topological_sort(&s).unwrap(), ["a".into(), "b".into()]);
    assert_eq!(algorithms::compressed_adjacency(&s).out_targets(), [1]);
    assert_eq!(sssp(&s, "a").unwrap().distance_to("b"), Ok(Some(1)));
    assert_eq!(take(&RANK_SLOTS), 0);
}

#[test]
fn a_small_branch_with_a_late_id_ranks_and_indexes_its_own_nodes_only() {
    use crate::graph::work::{INDEX_SLOTS, RANK_SLOTS, take};
    let mut g = Graph::undirected();
    g.add_nodes(["b", "a"]).unwrap();
    g.add_edges([("a", "b", 1)]).unwrap();
    let base = g.commit("two nodes");
    intern_elsewhere(&base, 5000);
    let mut w = base.branch();
    w.add_node("0").unwrap();
    let s = w.commit("a late one");
    assert_eq!((s.node_count(), s.state().bound), (3, 5003));
    take(&RANK_SLOTS);
    take(&INDEX_SLOTS);
    let csr = algorithms::compressed_adjacency(&s);
    assert_eq!(csr.out_targets(), [2, 1]);
    assert_eq!((take(&RANK_SLOTS), take(&INDEX_SLOTS)), (0, 3));
    // Where most handles are nodes, the array and the table cover all of them.
    let full = Snapshot::from_bytes(&s.to_bytes()).unwrap();
    algorithms::compressed_adjacency(&full);
    assert_eq!((take(&RANK_SLOTS), take(&INDEX_SLOTS)), (3, 3));
}

#[test]
fn hashing_an_empty_graph_takes_no_time_for_the_iterations() {
    use crate::algorithms::{weisfeiler_lehman_graph_hash, weisfeiler_lehman_subgraph_hashes};
    let hashes = |iterations| {
        let s = Graph::directed().commit("empty");
        let graph = weisfeiler_lehman_graph_hash(&s, iterations, 16, false, None).unwrap();
        let nodes = weisfeiler_lehman_subgraph_hashes(&s, iterations, 16, false, None, false);
        (graph, nodes.unwrap().len())
    };
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || send.send(hashes(usize::MAX)));
    let many = receive.recv_timeout(std::time::Duration::from_secs(60));
    assert_eq!(many, Ok(hashes(1)));
}

#[test]
fn the_index_by_handle_has_at_most_16_slots_per_node_and_edge() {
    use crate::algorithms::frozen::HandleIndex;
    for (edges, bound, array) in [(0, 16, true), (0, 17, false), (0, 31, false), (1, 32, true)] {
        match HandleIndex::new(&[15], edges, bound) {
            HandleIndex::Array(slots) => assert_eq!((array, slots.len()), (true, bound)),
            HandleIndex::Sorted(nodes) => assert_eq!((array, nodes.len()), (false, 1)),
        }
    }
}

#[test]
fn a_weighted_shortest_path_builds_no_view_and_labels_no_other_names() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let base = g.commit("one node");
    intern_elsewhere(&base, 300);
    let mut w = base.branch();
    w.add_node("b").unwrap();
    w.add_edges([("a", "b", 1)]).unwrap();
    let s = w.commit("a sparse branch");
    assert_eq!(
        shortest_path(&s, "a", "b").unwrap(),
        Some(vec!["a".into(), "b".into()])
    );
    assert!(s.frozen_if_built().is_none());
    let handles = crate::slots::few(s.state()).unwrap();
    let slots = crate::slots::Few(&handles, s.state().bound);
    let labels = algo::dijkstra_dense(slots, &s, 0, None, false, false, &mut Default::default());
    assert_eq!((s.state().bound, labels.unwrap().values.len()), (302, 2));
    algorithms::shortest_path_length(&s, "a", "b", true).unwrap();
    assert_eq!(s.frozen_if_built().unwrap().n(), 2);
}

/// Results on a version that uses few of the handles below its bound equal those on a compacted
/// copy, whether ties and neighbors are ordered by ranks or by comparing IDs.
#[test]
fn versions_with_scattered_handles_give_the_results_of_a_compacted_copy() {
    let mut rng = 11;
    for round in 0..24 {
        let directed = round % 2 == 0;
        let mut g = Graph::new(directed);
        g.add_nodes(["m", "c", "x"]).unwrap();
        let root = g.commit("root");
        let mut w = root.branch();
        // Two scattered groups of late IDs.
        intern_elsewhere(&root, 300);
        w.add_nodes(["z", "B", "k"]).unwrap();
        intern_elsewhere(&root, 900);
        w.add_nodes(["é", "a", "mm"]).unwrap();
        let ids = ["m", "c", "x", "z", "B", "k", "é", "a", "mm"];
        for _ in 0..16 {
            let (u, v) = (splitmix(&mut rng) % 9, splitmix(&mut rng) % 9);
            // Acyclic if directed, for the topological order.
            let (u, v) = if directed && u >= v { (v, u) } else { (u, v) };
            let (u, v) = (ids[u as usize], ids[v as usize]);
            if u != v && !w.has_edge(u, v) {
                let cost = Value::Float((splitmix(&mut rng) % 4) as f64);
                w.add_edge_with_attrs(u, v, splitmix(&mut rng) % 3, [("cost", cost)])
                    .unwrap();
            }
        }
        let s = w.commit("scattered");
        let compact = Snapshot::from_bytes(&s.to_bytes()).unwrap();
        assert_eq!((s.state().bound, compact.state().bound), (909, 9));
        let csr = |s: &Snapshot| {
            let c = algorithms::compressed_adjacency(s);
            let out = (c.ids().to_vec(), c.out_offsets().to_vec());
            let arcs = (c.out_targets().to_vec(), c.out_weights().to_vec());
            (out, arcs, c.in_sources().to_vec())
        };
        assert_eq!(csr(&s), csr(&compact), "round {round}");
        let paths = |s: &Snapshot| {
            let p = ShortestPaths::build(s, "m").unwrap();
            ids.map(|id| (p.distance_to(id).unwrap(), p.path_to(id).unwrap()))
        };
        assert_eq!(paths(&s), paths(&compact), "round {round}");
        assert_eq!(label_propagation(&s, 5), label_propagation(&compact, 5));
        let scores = |s: &Snapshot| pagerank(s, PageRankOptions::new()).unwrap();
        assert_eq!(scores(&s), scores(&compact));
        let costs = |s: &Snapshot| {
            algorithms::single_source_dijkstra_path_length(s, "m", "cost", None).unwrap()
        };
        assert_eq!(costs(&s), costs(&compact));
        let twice = |s: &Snapshot| algorithms::compose(s, s).unwrap().to_bytes();
        assert_eq!(twice(&s), twice(&compact));
        if directed {
            assert_eq!(topological_sort(&s), topological_sort(&compact));
        } else {
            let forest = minimum_spanning_forest(&s).unwrap();
            assert_eq!(Ok(&forest), minimum_spanning_forest(&compact).as_ref());
            assert_eq!(spanning_forest(&s).unwrap().edges(), forest);
        }
        let text = "MATCH (a)-[e]-(b) RETURN id(a), id(b)";
        let rows = |s: &Snapshot| query(s, text, &Default::default()).unwrap();
        assert_eq!(rows(&s), rows(&compact));
    }
}

/// The answers and statistics of everything that keeps values by handle in scratch arrays: on `s`,
/// and of the indexes brought from there to `later`.
fn answers_with_scratch_arrays(s: &Snapshot, later: &Snapshot) -> Vec<String> {
    let mut out = Vec::new();
    let policy = UpdatePolicy::Dynamic;
    macro_rules! index {
        ($build:expr, $i:ident => $answer:expr) => {
            let built = $build.unwrap();
            for $i in [&built, &built.at(later).unwrap()] {
                out.push(format!("{:?} {:?}", $answer, $i.stats()));
            }
        };
    }
    for id in ["m", "é"] {
        out.push(format!("{:?} {:?}", bfs(s, id), dfs(s, id)));
        out.push(format!(
            "{:?} {:?}",
            shortest_path(s, "m", id),
            dominator_tree(s, id)
        ));
        let options = SsspOptions::new().with_policy(policy);
        index!(ShortestPaths::build_with(s, id, options), i => (i.distances(), i.tree()));
        index!(Dominators::build_with(s, id, policy), i => i.tree());
    }
    index!(MaxFlow::build_with(s, "m", "é", policy), i => (i.value(), i.source_side()));
    let options = ConnectivityOptions::new()
        .with_policy(policy)
        .with_weak(true);
    index!(Components::build_with(s, options), i => i.components());
    out.push(format!("{:?}", strongly_connected_components(s)));
    if s.is_directed() {
        out.push(format!("{:?}", topological_sort(s)));
        index!(StrongComponents::build_with(s, policy), i => i.components());
    } else {
        out.push(format!("{:?} {:?}", bridges(s), articulation_points(s)));
        out.push(format!("{:?}", minimum_spanning_forest(s)));
        index!(SpanningForest::build_with(s, policy), i => i.edges());
        index!(CoreNumbers::build_with(s, policy), i => i.core_numbers());
        index!(Triangles::build_with(s, policy), i => i.node_triangles());
    }
    let program = "path(X, Y) :- edge(X, Y). path(X, Z) :- path(X, Y), edge(Y, Z).";
    out.push(format!(
        "{:?}",
        datalog(s, program).unwrap().relation("path")
    ));
    out
}

/// A branch with ten nodes and a few edges, and the same after some changes.
fn small_branch(root: &Snapshot, seed: u64) -> (Snapshot, Snapshot) {
    let mut rng = seed;
    let ids = ["m", "c", "x", "z", "B", "k", "é", "a", "mm", "b"];
    let mut w = root.branch();
    w.add_nodes(ids).unwrap();
    let mut edges = Vec::new();
    let acyclic = seed.is_multiple_of(3);
    for _ in 0..8 + seed % 12 {
        let (u, v) = (splitmix(&mut rng) % 10, splitmix(&mut rng) % 10);
        let (u, v) = if acyclic {
            (u.min(v), u.max(v))
        } else {
            (u, v)
        };
        let (u, v) = (ids[u as usize], ids[v as usize]);
        if !w.has_edge(u, v) && !(acyclic && u == v) {
            w.add_edge(u, v, splitmix(&mut rng) % 3).unwrap();
            edges.push((u, v));
        }
    }
    let s = w.commit("ten nodes");
    let mut w = s.branch();
    let (u, v) = edges[0];
    w.remove_edge(u, v).unwrap();
    w.remove_node("mm").unwrap();
    w.add_nodes(["late"]).unwrap();
    w.add_edges([("m", "late", 1), ("late", "é", 0)]).unwrap();
    (s, w.commit("changed"))
}

#[test]
fn a_branch_with_ten_nodes_does_not_pay_for_100_000_names() {
    use crate::graph::work::{HANDLE_SLOTS, INDEX_SLOTS, RANK_SLOTS, take};
    use crate::slots::CHOICE;

    // The number of blocks that an update copies depends on where the handles are.
    let without_copies = |answers: &[String]| -> Vec<String> {
        let one = |a: &String| match a.split_once("copied_blocks: ") {
            Some((head, tail)) => head.to_string() + tail.trim_start_matches(char::is_numeric),
            None => a.clone(),
        };
        answers.iter().map(one).collect()
    };
    for directed in [true, false] {
        let root = Graph::new(directed).commit("root");
        intern_elsewhere(&root, 100_000);
        for seed in 0..24 {
            let (s, later) = small_branch(&root, seed);
            assert_eq!((s.node_count(), s.state().bound > 100_000), (10, true));
            for counter in [&HANDLE_SLOTS, &INDEX_SLOTS, &RANK_SLOTS] {
                take(counter);
            }
            let found = answers_with_scratch_arrays(&s, &later);
            let slots = take(&HANDLE_SLOTS) + take(&INDEX_SLOTS) + take(&RANK_SLOTS);
            assert!((100..1_000).contains(&slots), "{slots} slots");

            let compact = |s: &Snapshot| Snapshot::from_bytes(&s.to_bytes()).unwrap();
            let (alone, alone_later) = small_branch(&compact(&root), seed);
            let expected = answers_with_scratch_arrays(&alone, &alone_later);
            assert_eq!(
                without_copies(&found),
                without_copies(&expected),
                "seed {seed}"
            );
            let copy = compact(&s);
            let fresh = answers_with_scratch_arrays(&copy, &copy);
            assert_eq!(found[0], fresh[0], "seed {seed}");
            if seed < 3 {
                // Arrays over all handles give the same, down to the blocks that updates copy.
                CHOICE.set(Some(true));
                let all = answers_with_scratch_arrays(&s, &later);
                CHOICE.set(None);
                assert!(take(&HANDLE_SLOTS) > 1_000_000);
                assert_eq!(found, all, "seed {seed}");
            }
        }
    }
}

#[test]
fn both_kinds_of_scratch_arrays_give_the_same_answers_and_statistics() {
    use crate::slots::CHOICE;
    for seed in 0..60 {
        let root = Graph::new(seed % 2 == 0).commit("root");
        intern_elsewhere(&root, [0, 30, 300, 2_000][seed as usize / 2 % 4]);
        let (s, later) = small_branch(&root, seed);
        let [all, few] = [true, false].map(|choice| {
            CHOICE.set(Some(choice));
            let answers = answers_with_scratch_arrays(&s, &later);
            CHOICE.set(None);
            answers
        });
        assert_eq!(all, few, "seed {seed}");
        assert_eq!(all, answers_with_scratch_arrays(&s, &later), "seed {seed}");
    }
}

#[test]
fn a_union_of_rdf_graphs_lists_scattered_nodes_in_id_order() {
    let root = Graph::new_multi(true).commit("empty");
    intern_elsewhere(&root, 1000);
    let mut w = root.branch();
    let quads = "PREFIX : <http://example.org/>
                 :g1 { :z :p :b . :a :p :c . :a :p :b } :g2 { :a :p :c . :z :p :a }";
    rdf::load_into(&mut w, quads, rdf::Format::TriG, &Default::default()).unwrap();
    let s = w.commit("scattered");
    assert!(s.tie_ranks(true).is_none());
    let compact = Snapshot::from_bytes(&s.to_bytes()).unwrap();
    let text = "PREFIX : <http://example.org/>
                SELECT ?s ?o FROM :g1 FROM :g2 { ?s :p ?o }";
    let rows = |s: &Snapshot| sparql::query(s, text, &Default::default()).unwrap();
    assert_eq!(rows(&s).solutions().unwrap().len(), 4);
    assert_eq!(rows(&s), rows(&compact));
}

/// What a version holds, as [`Graph::fill`] takes it.
fn content_of(s: &Snapshot) -> bulk::Content {
    let nodes = s.nodes();
    let at = |id: &Arc<str>| nodes.binary_search(id).unwrap() as u32;
    let some = |a: Arc<Attrs>| (!a.is_empty()).then_some(a);
    let edge = |(u, v, weight): &(Arc<str>, Arc<str>, u64)| bulk::Edge {
        u: at(u),
        v: at(v),
        weight: *weight,
        attrs: some(s.edge_attrs(u, v).unwrap()),
    };
    let node_attrs = |(i, id): (u32, &Arc<str>)| Some((i, some(s.node_attrs(id).unwrap())?));
    bulk::Content {
        node_attrs: (0..).zip(&nodes).filter_map(node_attrs).collect(),
        edges: s.edges().iter().map(edge).collect(),
        positions: None,
        nodes,
    }
}

/// Makes `content` with the edits that [`Graph::fill`] replaces.
fn add_content(g: &mut Graph, c: &bulk::Content) {
    let id = |i: u32| c.nodes[i as usize].clone();
    let ends = |e: &bulk::Edge| (id(e.u), id(e.v));
    g.unlocked(|g| {
        g.add_nodes(&c.nodes)?;
        g.add_edges(c.edges.iter().map(|e| (id(e.u), id(e.v), e.weight)))?;
        g.set_node_attrs(c.node_attrs.iter().flat_map(|(i, attrs)| {
            let entry = |(k, x): (&Arc<str>, &Value)| (id(*i), k.clone(), x.clone());
            attrs.iter().map(entry).collect::<Vec<_>>()
        }))?;
        g.set_edge_attrs(c.edges.iter().flat_map(|e| {
            let (u, v) = ends(e);
            let entry = |(k, x): (&Arc<str>, &Value)| (u.clone(), v.clone(), k.clone(), x.clone());
            let attrs = e.attrs.iter().flat_map(|a| a.iter());
            attrs.map(entry).collect::<Vec<_>>()
        }))
    })
    .unwrap();
}

/// Up to 300 nodes with a hub, self-loops, a heavy weight, and attributes on some elements.
fn some_version(rng: &mut u64, directed: bool, multi: bool) -> Snapshot {
    let n = 2 + splitmix(rng) % 300;
    let ids = scrambled_ids(n as usize);
    let mut g = Graph::with_lineage(version::Lineage::with_kind(directed, multi));
    g.add_nodes(&ids).unwrap();
    for i in 0..3 * n {
        let any = splitmix(rng) % n;
        let (u, v) = (if i < n { 0 } else { any }, splitmix(rng) % n);
        let (u, v) = (&ids[u as usize], &ids[v as usize]);
        let weight = if i == 7 { u64::MAX } else { splitmix(rng) % 9 };
        let attrs = [("k", Value::Int((splitmix(rng) % 3) as i64))];
        let attrs = &attrs[..(splitmix(rng) % 2) as usize];
        if multi {
            g.add_parallel_edges([(u, v, None::<&str>, weight, attrs.to_vec())])
                .unwrap();
        } else if !g.has_edge(u, v) {
            g.add_edge_with_attrs(u, v, weight, attrs.to_vec()).unwrap();
        }
        if i % 5 == 0 {
            g.set_node_attr(u, "k", 1).unwrap();
            g.set_node_attr(v, "j", i as i64).unwrap();
        }
    }
    g.commit("")
}

#[test]
fn a_version_filled_in_one_pass_is_the_one_that_edits_make() {
    let mut rng = 5;
    let nothing = Graph::directed().commit("");
    for round in 0..64 {
        let (directed, multi) = (round % 2 == 0, round % 4 < 2);
        let source = some_version(&mut rng, directed, multi);
        let mut content = content_of(&source);
        if round % 3 == 0 {
            content.positions = Some(content.nodes.iter().cloned().zip(0..).collect());
        }
        let start = || {
            let mut g = Graph::with_lineage(version::Lineage::with_kind(directed, multi));
            let before = match round / 4 % 4 {
                // A new lineage, and one with a version to compare with.
                0 => return (None, g),
                1 => g.commit("nothing"),
                // Other branches have interned IDs, in an order of their own.
                2 => {
                    let nothing = g.commit("nothing");
                    let theirs = content.nodes.iter().rev().step_by(2);
                    let mut other = nothing.branch();
                    other.add_nodes(theirs).unwrap();
                    other.add_node("other").unwrap();
                    nothing
                }
                // The same content, whose nodes are removed.
                _ => {
                    add_content(&mut g, &content);
                    g.commit("the same")
                }
            };
            let mut g = before.branch();
            g.remove_nodes(before.nodes()).unwrap();
            (Some(before), g)
        };
        let ((root, mut filled), (other_root, mut edited)) = (start(), start());
        let before = filled.storage_stats();
        if round % 5 == 0 {
            filled.transaction(|g| g.fill(content.clone())).unwrap();
        } else {
            filled.fill(content.clone()).unwrap();
        }
        add_content(&mut edited, &content);
        // Every entry and every trie node is written once.
        let written = filled.storage_stats();
        let loops = content.edges.iter().filter(|e| e.u == e.v).count();
        let entries = 2 * content.edges.len() - if directed { 0 } else { loops };
        assert_eq!(
            written.bucket_entries_written - before.bucket_entries_written,
            entries as u64
        );
        let tries = {
            let s = &filled.state;
            s.nodes.node_count() + s.node_attrs.node_count() + s.edge_attrs.node_count()
        };
        assert_eq!(
            written.trie_nodes_created - before.trie_nodes_created,
            tries
        );

        // Later versions copy and share the same parts.
        let versions = |g: &mut Graph| {
            let (hub, leaf) = (&content.nodes[0], &content.nodes[content.nodes.len() / 2]);
            let first = g.commit("filled");
            g.remove_node(leaf).unwrap();
            let second = g.commit("without a node");
            g.add_node(leaf).unwrap();
            if multi {
                g.add_parallel_edge(leaf, hub, None, 3, NO_ATTRS).unwrap();
            } else {
                g.add_edge(leaf, hub, 3).unwrap();
                g.set_edge_attr(leaf, hub, "k", 1).unwrap();
            }
            g.set_node_attr(hub, "k", 5).unwrap();
            [first, second, g.commit("with it again")]
        };
        let (a, b) = (versions(&mut filled), versions(&mut edited));
        let copy = source.branch().commit("filled");
        assert_eq!(a[0].to_bytes(), copy.to_bytes());
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            let same = |f: &dyn Fn(&Snapshot) -> String| {
                assert_eq!(f(x), f(y), "round {round}, version {i}");
            };
            same(&|s| s.commit_id().to_string());
            same(&|s| format!("{:?}", (s.state().bound, s.state().weight_bound)));
            same(&|s| {
                format!(
                    "{:?}",
                    s.nodes().iter().map(|n| handle(s, n)).collect::<Vec<_>>()
                )
            });
            same(&|s| format!("{:?}", s.storage_footprint(&nothing)));
        }
        for i in 1..a.len() {
            let own = |v: &[Snapshot]| v[i].storage_footprint(&v[i - 1]);
            assert_eq!(own(&a), own(&b), "round {round}, version {i}");
        }
        // The change sets are the same, down to their size.
        if let (Some(root), Some(other)) = (root, other_root) {
            let changes = diff(&root, &a[0]).unwrap();
            assert_eq!(changes, diff(&other, &b[0]).unwrap(), "round {round}");
            assert_eq!(changes.is_empty(), round / 4 % 4 == 3);
            let size = |s: &Snapshot| s.meta().delta.heap_bytes();
            assert_eq!(size(&a[0]), size(&b[0]));
        }
    }
}

#[test]
fn a_failed_transaction_takes_back_a_filled_version() {
    let empty = Graph::new_multi(true).commit("empty");
    let symbols = &empty.inner.lineage.symbols;
    let load = |g: &mut Graph, text: &str| {
        rdf::load_into(g, text, rdf::Format::NTriples, &Default::default())
    };
    let mut w = empty.branch();
    let failed = w.transaction(|g| {
        load(g, "<urn:a> <urn:p> <urn:b> .\n<urn:c> <urn:p> <urn:b> .")?;
        assert_eq!((g.node_count(), g.edge_count()), (3, 2));
        g.add_node("urn:b")
    });
    assert_eq!(failed, Err(Error::NodeExists("urn:b".into())));
    assert_eq!((w.node_count(), w.edge_count(), symbols.len()), (0, 0, 0));
    assert!(!w.has_uncommitted_edits());
    // The next document takes the handles that became free.
    load(&mut w, "<urn:x> <urn:p> <urn:y> .").unwrap();
    let s = w.commit("loaded");
    assert_eq!((s.nodes().len(), s.state().bound, symbols.len()), (2, 2, 2));
    assert_eq!(diff(&empty, &s).unwrap().len(), 4);
}

#[test]
fn a_history_does_not_need_the_name_of_what_a_transaction_has_taken_back() {
    let mut g = Graph::undirected();
    g.add_nodes(["u", "v"]).unwrap();
    g.add_edge("u", "v", 3).unwrap();
    let s = g.commit("");
    let symbols = &s.inner.lineage.symbols;
    // A reader has looked the handle up while the transaction ran, and goes on when that has failed.
    let mut looked_up = None;
    let failed = s.branch().transaction(|g| {
        g.add_node("tmp")?;
        looked_up = symbols.lookup("tmp");
        g.add_node("u")
    });
    assert_eq!(failed, Err(Error::NodeExists("u".into())));
    let (u, tmp) = (symbols.lookup("u").unwrap(), looked_up.unwrap());
    assert_eq!(symbols.lookup("tmp"), None);
    for (a, b) in [(u, tmp), (tmp, u), (tmp, tmp)] {
        assert_eq!(s.history_of_edge(a, b), []);
    }
    assert_eq!(s.edge_history("v", "u").len(), 1);
}

#[test]
fn composite_edits_move_only_the_keys_they_touch_into_the_pending_set() {
    use crate::graph::work::{PENDING_ENTRIES_MOVED as MOVED, take};
    // Each edit touches two keys (a node or an edge, and one attribute); the work stays linear
    // in the number of edits however many changes are pending already.
    for k in [100usize, 200] {
        let mut g = Graph::directed();
        g.add_node("seed").unwrap();
        let base = g.commit("base");
        let mut w = base.branch();
        take(&MOVED);
        for i in 0..k {
            w.add_node_with_attrs(&format!("x{i}"), [("k", Value::Int(i as i64))])
                .unwrap();
        }
        assert_eq!(take(&MOVED), 2 * k);
        let d = diff(&base, &w.commit("nodes")).unwrap();
        assert_eq!((d.len(), d.added_nodes.len()), (2 * k, k));

        let mut m = Graph::new_multi(true);
        m.add_nodes((0..k).map(|i| i.to_string())).unwrap();
        for i in 0..k {
            let n = i.to_string();
            m.add_parallel_edge(&n, &n, Some("x"), 2, NO_ATTRS).unwrap();
        }
        let mbase = m.commit("loops");
        let mut w = mbase.branch();
        take(&MOVED);
        for i in 0..k {
            let n = i.to_string();
            w.set_parallel_edge(&n, &n, "x", 1, NO_ATTRS).unwrap();
        }
        assert_eq!(take(&MOVED), 2 * k);
        let tip = w.commit("cheaper loops");
        let d = diff(&mbase, &tip).unwrap();
        assert_eq!((d.weight_changes.len(), d.edge_attr_changes.len()), (k, k));
    }
}

const NO_ATTRS: [(&str, Value); 0] = [];

#[test]
fn a_batch_of_parallel_edges_writes_each_pair_once() {
    use crate::graph::work::{
        EDGE_ATTR_ENTRIES_WRITTEN as ENTRIES, EDGE_ATTRS_WRITTEN as RECORDS, RECORD_DECODES, take,
    };
    let k = 400usize;
    for directed in [true, false] {
        let mut g = Graph::new_multi(directed);
        g.add_nodes(["a", "b", "c"]).unwrap();
        g.add_parallel_edge("a", "b", Some("old"), 7, NO_ATTRS)
            .unwrap();
        let base = g.commit("base");
        let mut w = base.branch();
        for c in [&ENTRIES, &RECORDS, &RECORD_DECODES] {
            take(c);
        }
        // Half of the edges join a pair that has one, half connect a new pair.
        let keys = w
            .add_parallel_edges((0..2 * k).map(|i| {
                let v = if i % 2 == 0 { "b" } else { "c" };
                ("a", v, None::<&str>, (2 * k - i) as u64, NO_ATTRS)
            }))
            .unwrap();
        assert_eq!((&*keys[2 * k - 2], &*keys[2 * k - 1]), ("400", "399"));
        let written = |w: &Graph| {
            let s = w.storage_stats();
            (s.buckets_rebuilt, s.bucket_entries_written)
        };
        // Both pairs belong to `a`: one attribute bucket with two entries, and one record map per
        // pair. The adjacency buckets change once for the new minimum and once for the new edge.
        assert_eq!(
            (take(&RECORDS), take(&ENTRIES), take(&RECORD_DECODES)),
            (2 * k + 1, 2, 0)
        );
        assert_eq!(written(&w), (4, 5));
        assert_eq!((w.weight("a", "b"), w.weight("a", "c")), (Ok(2), Ok(1)));
        // More expensive parallel edges leave the projected edge alone.
        w.add_parallel_edges((0..k).map(|_| ("a", "b", None::<&str>, 9, NO_ATTRS)))
            .unwrap();
        assert_eq!(written(&w), (4, 5));
        assert_eq!((take(&RECORDS), take(&ENTRIES)), (2 * k + 1, 2));
        let s = w.commit("batch");
        assert_eq!(s.parallel_edge_count(), Ok(3 * k + 1));
        assert_eq!(diff(&base, &s).unwrap().edge_attr_changes.len(), 3 * k);
    }
}

#[test]
fn records_are_added_with_their_nodes_and_every_key_once() {
    use crate::graph::work::{EDGE_ATTRS_WRITTEN as RECORDS, take};
    let record = |weight: u64| crate::multi::record(weight, crate::attrs::empty_attrs());
    let edge = |u, v, key: &str, weight| (u, v, Arc::from(key), record(weight));
    for directed in [true, false] {
        let mut g = Graph::new_multi(directed);
        g.add_nodes(["a", "b"]).unwrap();
        g.add_parallel_edge("a", "b", Some("k"), 4, NO_ATTRS)
            .unwrap();
        let base = g.commit("base");
        let mut w = base.branch();
        let edges = [
            edge("a", "b", "k", 0),
            edge("d", "a", "new", 3),
            edge("a", "d", "new", 2),
            edge("a", "b", "cheap", 1),
            edge("a", "b", "cheap", 0),
        ];
        take(&RECORDS);
        w.add_records(&edges).unwrap();
        // What a pair has already stays: from before, or from an edge before in the list.
        assert_eq!(w.weight("a", "b"), Ok(1));
        assert_eq!(w.weight("d", "a"), Ok(3));
        assert!(w.has_edge("a", "d"));
        assert_eq!(take(&RECORDS), if directed { 4 } else { 3 });
        let next = w.commit("");
        let change = diff(&base, &next).unwrap();
        let expected = if directed { 3 } else { 2 };
        assert_eq!(change.edge_attr_changes.len(), expected);
        assert_eq!(change.added_nodes, ["d".into()]);
        // Nothing new writes nothing.
        w.add_records(&edges).unwrap();
        assert_eq!(take(&RECORDS), 0);
        assert!(diff(&next, &w.commit("")).unwrap().is_empty());
    }
    let mut simple = Graph::directed();
    let refused = simple.add_records(&[edge("a", "b", "k", 1)]);
    assert_eq!(refused, Err(Error::RequiresMultigraph));
    assert_eq!(simple.node_count(), 0);
}

#[test]
fn a_projected_edge_with_a_wrong_weight_is_noticed() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    for first in [true, false] {
        let mut g = Graph::new_multi(false);
        g.add_nodes(["a", "b", "c"]).unwrap();
        g.add_parallel_edge("b", "a", None, 3, NO_ATTRS).unwrap();
        assert!(g.is_projection(None));
        if !first {
            g.commit("a version to compare with");
        }
        let wrong = |g: &mut Graph, edit: fn(&mut Graph) -> crate::Result<()>| {
            g.unlocked(edit).unwrap();
            assert!(!g.is_projection(None));
            let commit = catch_unwind(AssertUnwindSafe(|| g.commit("wrong")));
            assert_eq!(commit.is_err(), cfg!(debug_assertions));
        };
        wrong(&mut g, |g| g.set_weight("a", "b", 1));
        // An edge that nothing stands for.
        g.unlocked(|g| g.set_weight("a", "b", 3)).unwrap();
        assert!(g.is_projection(None));
        wrong(&mut g, |g| g.add_edge("a", "c", 1));
    }
}

#[test]
fn a_statement_that_creates_parallel_edges_writes_their_pair_once() {
    use crate::graph::work::{EDGE_ATTRS_WRITTEN as RECORDS, take};
    let mut g = Graph::new_multi(true);
    g.add_nodes(["a", "b"]).unwrap();
    g.add_parallel_edge("a", "b", None, 3, NO_ATTRS).unwrap();
    take(&RECORDS);
    let text = "MATCH (a), (b) WHERE id(a) = 'a' AND id(b) = 'b' \
                UNWIND range(1, 50) AS i CREATE (a)-[:R {i: i}]->(b)";
    crate::execute(&mut g, text, &Default::default()).unwrap();
    assert_eq!(take(&RECORDS), 51);
    assert_eq!(g.commit("").parallel_edge_count(), Ok(51));
}

#[test]
fn transactions_merge_into_or_restore_the_pending_set() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let base = g.commit("base");
    let mut w = base.branch();
    w.add_node("x").unwrap();
    w.set_node_attr("x", "k", 1).unwrap();
    // A composite edit of a pending key keeps its first before and takes the last after.
    let raise = GraphDiff {
        node_attr_changes: vec![(
            "x".into(),
            "k".into(),
            Some(Value::Int(1)),
            Some(Value::Int(2)),
        )],
        ..GraphDiff::default()
    };
    w.apply_diff(&raise).unwrap();
    // A failing one restores the state and the pending set.
    let failed = w.transaction(|g| {
        g.remove_node("x")?;
        g.add_node("a")
    });
    assert_eq!(failed, Err(Error::NodeExists("a".into())));
    assert!(w.has_node("x"));
    let tip = w.commit("tip");
    let d = diff(&base, &tip).unwrap();
    assert_eq!(d.added_nodes, vec![Arc::<str>::from("x")]);
    assert_eq!(
        d.node_attr_changes,
        vec![("x".into(), "k".into(), None, Some(Value::Int(2)))]
    );
    assert_eq!(d.len(), 2);
    assert_eq!(
        (
            tip.meta().delta.nodes.len(),
            tip.meta().delta.node_attrs().len()
        ),
        (1, 1)
    );
    assert!(base.has_node("a") && !base.has_node("x"));
}

#[test]
fn a_failed_transaction_takes_back_only_the_ids_that_nobody_else_interned() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let base = g.commit("base");
    let symbols = &base.inner.lineage.symbols;
    let ids = |s: &Snapshot| s.nodes().iter().map(|n| n.to_string()).collect::<Vec<_>>();
    let (mut w, mut sibling) = (base.branch(), base.branch());
    w.add_node("pending").unwrap();
    let failed = w.transaction(|g| {
        g.add_nodes(["t1", "shared", "t2"])?;
        sibling.add_nodes(["shared", "own"])?;
        // A nested failure takes back its own IDs only.
        let nested = g.transaction(|g| {
            g.add_nodes(["t3", "t4"])?;
            g.add_node("t1")
        });
        assert_eq!(nested, Err(Error::NodeExists("t1".into())));
        assert_eq!(
            (symbols.lookup("t3"), symbols.lookup("t1")),
            (None, Some(3))
        );
        g.add_nodes(["t5"])?;
        g.add_edges([("a", "t1", 1), ("a", "t5", 1), ("t2", "a", 1)])?;
        g.add_node("a")
    });
    assert_eq!(failed, Err(Error::NodeExists("a".into())));
    // a, b, pending, shared and own are left.
    assert_eq!(symbols.len(), 5);
    assert!(
        ["t1", "t2", "t3", "t4", "t5"]
            .iter()
            .all(|t| symbols.lookup(t).is_none())
    );
    // New IDs take the handles that became free; every version keeps its own names.
    w.transaction(|g| g.add_nodes(["n1", "n2", "n3"])).unwrap();
    w.add_edges([
        ("a", "n3", 1),
        ("a", "n1", 2),
        ("a", "n2", 3),
        ("a", "b", 4),
    ])
    .unwrap();
    let (tip, other) = (w.commit("tip"), sibling.commit("sibling"));
    assert_eq!(ids(&tip), ["a", "b", "n1", "n2", "n3", "pending"]);
    assert_eq!(ids(&other), ["a", "b", "own", "shared"]);
    assert_eq!(ids(&base), ["a", "b"]);
    assert_eq!((symbols.len(), tip.state().bound), (8, 8));
    let neighbors = |s: &Snapshot| s.neighbors("a").unwrap();
    let compact = Snapshot::from_bytes(&tip.to_bytes()).unwrap();
    assert_eq!(neighbors(&tip), neighbors(&compact));
    assert_eq!(diff(&base, &tip).unwrap().added_nodes.len(), 4);
}

#[test]
fn a_failed_update_request_takes_back_every_id_it_interned() {
    let s = rdf::parse(
        "<urn:a> <urn:p> <urn:b> .",
        rdf::Format::NTriples,
        &Default::default(),
        "",
    )
    .unwrap();
    let symbols = &s.inner.lineage.symbols;
    let update = |g: &mut Graph, text: &str| sparql::update(g, text, &Default::default());
    let pending = "INSERT DATA { <urn:b> <urn:p> <urn:early> . _:x <urn:p> <urn:b> }";
    let mut twin = s.branch();
    update(&mut twin, pending).unwrap();
    let mut w = s.branch();
    update(&mut w, pending).unwrap();
    let interned = symbols.len();
    // Many IDs, one of them a blank node whose label the workspace already uses.
    let many: String = (0..3000)
        .map(|i| format!("<urn:z{i}> <urn:p> <urn:b> ."))
        .collect();
    let request = format!(
        "INSERT DATA {{ {many} _:x <urn:q> <urn:b> }} ;
         INSERT {{ ?s <urn:r> <urn:later> }} WHERE {{ ?s <urn:q> ?o }} ;
         DROP GRAPH <urn:missing>"
    );
    assert!(update(&mut w, &request).is_err());
    assert_eq!(symbols.len(), interned);
    // The pending changes are intact, and the next ID gets the handle it would have got.
    update(&mut w, "INSERT DATA { <urn:b> <urn:p> <urn:c> }").unwrap();
    let after = w.commit("");
    assert_eq!(after.state().bound, interned + 1);
    update(&mut twin, "INSERT DATA { <urn:b> <urn:p> <urn:c> }").unwrap();
    assert_eq!(after.to_bytes(), twin.commit("").to_bytes());
    assert_eq!(symbols.len(), interned + 1);
    // Without the failing operation the request keeps its IDs.
    let request = request.replace("DROP GRAPH", "DROP SILENT GRAPH");
    update(&mut w, &request).unwrap();
    assert!(symbols.lookup("urn:z2999").is_some() && symbols.lookup("urn:later").is_some());
}

#[test]
fn a_rejected_amend_takes_back_the_ids_of_its_correction() {
    let history = || {
        let mut g = Graph::directed();
        g.add_nodes(["a", "b"]).unwrap();
        g.add_edge("a", "b", 1).unwrap();
        let root = g.commit("root");
        g.set_weight("a", "b", 2).unwrap();
        let later = g.commit("later");
        (g, root, later)
    };
    let (mut g, root, later) = history();
    let symbols = &root.inner.lineage.symbols;
    let mut correction = GraphDiff {
        added_nodes: (0..5000).map(|i| format!("new{i}").into()).collect(),
        weight_changes: vec![("a".into(), "b".into(), 1, 3)],
        ..GraphDiff::default()
    };
    let amended =
        |tip: &Snapshot, changes: &GraphDiff| amend(tip, root.version_id(), changes, "correction");
    let failed = amended(&later, &correction);
    assert!(
        matches!(failed, Err(Error::ReplayConflict { .. })),
        "{failed:?}"
    );
    assert_eq!(symbols.len(), 2);
    // The next version has the storage bound and the labels of a lineage without the failure.
    let (mut control, ..) = history();
    let paths = sssp(&later, "a").unwrap();
    let [next, twin] = [&mut g, &mut control].map(|g| {
        g.add_nodes((0..500).map(|i| i.to_string())).unwrap();
        g.add_edges((0..500).map(|i| ("a".to_string(), i.to_string(), 1)))
            .unwrap();
        g.commit("next")
    });
    assert_eq!((next.state().bound, twin.state().bound), (502, 502));
    assert!(paths.at(&next).unwrap().stats().densified);
    // A correction that applies interns its IDs once.
    correction.weight_changes.clear();
    for _ in 0..2 {
        let tip = amended(&next, &correction).unwrap();
        assert_eq!((tip.node_count(), symbols.len()), (5502, 5502));
    }
}

/// Threads run transactions, half of which fail, on branches of one lineage and share many IDs.
/// Every version has the content of a model, and the lineage holds the IDs of successes only.
#[test]
fn concurrent_transactions_keep_versions_intact_and_no_id_of_a_failure() {
    use std::collections::BTreeSet;
    let mut g = Graph::directed();
    g.add_node("hub").unwrap();
    let base = g.commit("base");
    let work = |thread: u64| {
        let mut rng = thread;
        let mut w = base.branch();
        let mut kept = BTreeSet::from(["hub".to_string()]);
        for round in 0..150 {
            let mut fresh = BTreeSet::new();
            for _ in 0..1 + splitmix(&mut rng) % 12 {
                let own = splitmix(&mut rng).is_multiple_of(3);
                let i = splitmix(&mut rng) % 400;
                fresh.insert(if own {
                    format!("{i}-of-{thread}")
                } else {
                    format!("s{i}")
                });
            }
            let fresh: Vec<String> = fresh.difference(&kept).cloned().collect();
            let fails = splitmix(&mut rng).is_multiple_of(2);
            let out = w.transaction(|g| {
                g.add_nodes(&fresh)?;
                g.add_edges(fresh.iter().map(|n| ("hub", n.as_str(), 1)))?;
                if fails { g.add_node("hub") } else { Ok(()) }
            });
            assert_eq!(out.is_err(), fails);
            if !fails {
                kept.extend(fresh);
            }
            if round % 10 == 9 {
                let s = w.commit("");
                let nodes: Vec<Arc<str>> = kept.iter().map(|n| n.as_str().into()).collect();
                assert_eq!(s.nodes(), nodes);
                let hub: Vec<Arc<str>> = s
                    .neighbors("hub")
                    .unwrap()
                    .into_iter()
                    .map(|n| n.0)
                    .collect();
                assert!(hub.iter().eq(nodes.iter().filter(|n| &***n != "hub")));
                assert!(algorithms::compressed_adjacency(&s).ids().iter().eq(&nodes));
            }
        }
        kept
    };
    let kept: BTreeSet<String> = std::thread::scope(|scope| {
        let threads: Vec<_> = (1..=6).map(|t| scope.spawn(move || work(t))).collect();
        let sets = threads.into_iter().map(|t| t.join().unwrap());
        sets.flatten().collect()
    });
    let symbols = &base.inner.lineage.symbols;
    assert_eq!(symbols.len(), kept.len());
    assert!(kept.iter().all(|n| symbols.lookup(n).is_some()));
}

#[test]
fn parallel_edge_reads_decode_and_sort_only_what_they_return() {
    use crate::graph::work::{RECORD_DECODES, SORTED_NODE_LISTS, take};
    let isolated: Vec<String> = (0..500).map(|i| format!("iso{i:03}")).collect();
    let k = 100usize;
    for directed in [true, false] {
        let mut g = Graph::new_multi(directed);
        g.add_nodes(["a", "b"]).unwrap();
        g.add_nodes(&isolated).unwrap();
        let empty = g.commit("isolated nodes");
        take(&SORTED_NODE_LISTS);
        assert_eq!(empty.parallel_edge_count().unwrap(), 0);
        assert_eq!(take(&SORTED_NODE_LISTS), 0);
        for i in 0..k {
            let key = format!("k{i:03}");
            let attrs = [("i", Value::Int(i as i64))];
            g.add_parallel_edge("b", "a", Some(&key), i as u64, attrs)
                .unwrap();
        }
        let s = g.commit("keys");
        take(&RECORD_DECODES);
        assert_eq!(s.parallel_edge_count().unwrap(), k);
        let e = s.parallel_edge("b", "a", "k042").unwrap();
        assert_eq!((take(&RECORD_DECODES), take(&SORTED_NODE_LISTS)), (1, 0));
        let (u, v) = if directed { ("b", "a") } else { ("a", "b") };
        assert_eq!((&*e.u, &*e.v, &*e.key, e.weight), (u, v, "k042", 42));
        assert_eq!(e.attrs.get("i"), Some(&Value::Int(42)));
        assert_eq!(s.parallel_edge("a", "b", "k042").is_ok(), !directed);
        let not_found = |key: &str| Error::ParallelEdgeNotFound {
            u: "b".into(),
            v: "a".into(),
            key: key.into(),
        };
        assert_eq!(
            s.parallel_edge("b", "a", "absent"),
            Err(not_found("absent"))
        );
        assert_eq!(
            s.parallel_edge("b", "zz", "k000"),
            Err(Error::NodeNotFound("zz".into()))
        );
        // Counts agree with the full listing after removal, merge, time travel and decoding.
        let count = |s: &Snapshot| {
            let n = s.parallel_edge_count().unwrap();
            assert_eq!(n, s.parallel_edges().unwrap().len());
            n
        };
        let mut w = s.branch();
        w.remove_node("a").unwrap();
        assert_eq!(count(&w.commit("removed")), 0);
        let (mut x, mut y) = (s.branch(), s.branch());
        x.add_parallel_edge("a", "b", Some("x"), 1, Vec::<(&str, Value)>::new())
            .unwrap();
        y.remove_parallel_edge("b", "a", "k000").unwrap();
        let merged = merge(&x.commit("x"), &y.commit("y"), "merged").unwrap();
        assert_eq!(count(&merged), k);
        assert_eq!(count(&merged.parent().unwrap()), k + 1);
        assert_eq!(count(&Snapshot::from_bytes(&merged.to_bytes()).unwrap()), k);
    }
}

#[test]
fn versions_hold_no_more_nodes_than_a_snapshot_stores() {
    use crate::graph::{MAX_LIVE_NODES, live_nodes_fit};
    let max = u32::MAX as usize;
    // The format stores fewer than 2^32 - 1 nodes; edits and the decoder share this limit, one
    // below the number of distinct IDs a lineage can intern.
    assert_eq!(MAX_LIVE_NODES, max - 1);
    assert!(live_nodes_fit(0, max - 1) && live_nodes_fit(max - 2, 1));
    assert!(!live_nodes_fit(0, max) && !live_nodes_fit(max - 1, 1));
    assert!(!live_nodes_fit(max, 0) && !live_nodes_fit(usize::MAX, 1));
    #[cfg(target_pointer_width = "64")]
    assert!(!live_nodes_fit(0, max + 1));
    assert_eq!(MAX_LIVE_NODES + 1, crate::symbols::MAX_HANDLES);
}

#[test]
fn removed_nodes_leave_no_vacant_trie_leaves() {
    use crate::graph::NODE_LEAF;
    let ids: Vec<String> = (0..1024).map(|i| format!("n{i:04}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(&ids).unwrap();
    g.set_node_attrs(ids.iter().map(|n| (n.as_str(), "k", Value::Int(1))))
        .unwrap();
    let base = g.commit("full");
    let leaves = |s: &Snapshot| s.storage_sharing(s).leaves;
    let full = (1024 / NODE_LEAF) as u64;
    assert_eq!(leaves(&base), full);
    let mut half = base.branch();
    half.remove_nodes(&ids[..512]).unwrap();
    let half = half.commit("half");
    let mut none = base.branch();
    none.remove_nodes(&ids).unwrap();
    let none = none.commit("none");
    assert_eq!((leaves(&half), leaves(&none)), (full / 2, 0));
    assert_eq!(none.state().nodes.node_count(), 1);
    assert_eq!(none.state().node_attrs.node_count(), 1);
    assert_eq!(none.to_bytes(), Graph::directed().commit("none").to_bytes());
    // The original and the partly retained sibling are intact.
    assert_eq!(
        (leaves(&base), base.node_count(), half.node_count()),
        (full, 1024, 512)
    );
    assert_eq!(half.node_attr(&ids[600], "k").unwrap(), Some(Value::Int(1)));
    // Rebuilding the full version from the empty one restores its storage.
    let back = none.parent().unwrap();
    assert_eq!((leaves(&back), back.to_bytes()), (full, base.to_bytes()));
}

#[test]
fn ancestry_checks_and_one_sided_walks_collect_only_the_paths_they_use() {
    use crate::graph::work::{PATH_ENTRIES, take};
    let mut g = Graph::directed();
    g.add_node("x").unwrap();
    let root = g.commit("root");
    let mut tip = root.clone();
    for i in 0..300 {
        tip = g.commit(&i.to_string());
    }
    let mut side = root.branch();
    side.add_node("s").unwrap();
    let sibling = side.commit("sibling");
    let other = Graph::directed().commit("another lineage");
    take(&PATH_ENTRIES);
    // Ancestry predicates walk parent links in constant space.
    assert!(root.is_ancestor_of(&tip) && tip.is_ancestor_of(&tip));
    assert!(!tip.is_ancestor_of(&root) && !root.is_ancestor_of(&other));
    assert!(!sibling.is_ancestor_of(&tip) && !tip.is_ancestor_of(&sibling));
    let rebuilt = tip.parent().unwrap();
    assert!(rebuilt.is_ancestor_of(&tip) && !tip.is_ancestor_of(&rebuilt));
    assert_eq!(take(&PATH_ENTRIES), 0);
    // One-sided operations collect only the side they replay: nothing when it is empty.
    assert!(diff_since_common_ancestor(&tip, &root).unwrap().is_empty());
    assert!(rebase(&root, &tip).unwrap().same_version(&tip));
    assert_eq!(take(&PATH_ENTRIES), 0);
    let added: Vec<Arc<str>> = vec!["s".into()];
    assert_eq!(
        diff_since_common_ancestor(&tip, &sibling)
            .unwrap()
            .added_nodes,
        added
    );
    assert_eq!(take(&PATH_ENTRIES), 1);
    let moved = rebase(&sibling, &tip).unwrap();
    assert_eq!(take(&PATH_ENTRIES), 1);
    assert!(moved.has_node("s") && moved.depth() == tip.depth() + 1);
    // A diff uses both sides.
    assert_eq!(diff(&tip, &sibling).unwrap().added_nodes, added);
    assert_eq!(take(&PATH_ENTRIES), 301);
}

#[test]
fn new_trie_roots_count_as_created_nodes() {
    let added = |base: &Snapshot, next: &Snapshot| {
        next.storage_sharing(next).trie_nodes - base.storage_sharing(base).trie_nodes
    };
    // One node past a full node trie of height 1 or 2 (leaves of `NODE_LEAF` entries under
    // branches of 32): a new root, the branches below it and a leaf.
    let height_1 = crate::graph::NODE_LEAF * 32;
    for (n, created) in [(height_1, 3u64), (height_1 * 32, 4)] {
        let mut g = Graph::directed();
        g.add_nodes((0..n).map(|i| i.to_string())).unwrap();
        let base = g.commit("full");
        let mut child = base.branch();
        child.add_node("new").unwrap();
        let st = child.storage_stats();
        let next = child.commit("grown");
        assert_eq!((st.trie_nodes_created, st.trie_nodes_copied), (created, 0));
        assert_eq!(added(&base, &next), created);
    }
    // A sparse insertion that adds two levels at once (handle 40000 into an empty trie).
    let root = Graph::directed().commit("empty");
    let mut sibling = root.branch();
    sibling
        .add_nodes((0..40_000).map(|i| format!("s{i}")))
        .unwrap();
    let mut w = root.branch();
    w.add_node("far").unwrap();
    let st = w.storage_stats();
    let far = w.commit("far");
    assert_eq!(st.trie_nodes_created, 5);
    assert_eq!(added(&root, &far), 5);
}

#[test]
fn visitors_keep_no_iterator_stack() {
    use crate::graph::work::{PVEC_ITERATORS, take};
    let chain: Vec<String> = (0..2000).map(|i| format!("v{i:04}")).collect();
    for directed in [true, false] {
        let empty = Graph::new(directed).commit("empty");
        let mut g = Graph::new(directed);
        g.add_nodes(["a", "b", "c"]).unwrap();
        g.add_edges([("a", "b", 1), ("b", "c", 2), ("c", "c", 3)])
            .unwrap();
        let one_leaf = g.commit("one leaf");
        let mut g = Graph::new(directed);
        g.add_nodes(&chain).unwrap();
        g.add_edges(chain.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
            .unwrap();
        g.add_edge(&chain[0], &chain[0], 5).unwrap();
        let levels = g.commit("several levels");
        for s in [&empty, &one_leaf, &levels] {
            take(&PVEC_ITERATORS);
            let (mut nodes, mut edges, mut loops) = (0, 0, 0);
            s.for_each_node(|_| nodes += 1);
            s.for_each_edge(|u, v, _| {
                edges += 1;
                loops += usize::from(u == v);
            });
            assert_eq!(take(&PVEC_ITERATORS), 0);
            assert_eq!((nodes, edges), (s.node_count(), s.edge_count()));
            assert_eq!(loops, usize::from(s.node_count() > 0));
            let mut seen = Vec::new();
            s.for_each_edge(|u, v, w| seen.push((Arc::from(u), Arc::from(v), w)));
            seen.sort();
            let mut listed = s.edges();
            if !directed {
                // `edges()` lists undirected edges smaller ID first; visitors in either order.
                for e in &mut seen {
                    if e.0 > e.1 {
                        std::mem::swap(&mut e.0, &mut e.1);
                    }
                }
                seen.sort();
            }
            listed.sort();
            assert_eq!(seen, listed);
        }
    }
}

#[test]
fn node_batches_report_the_first_invalid_id_in_input_order() {
    let mut g = Graph::directed();
    g.add_node("x").unwrap();
    let base = g.commit("x");
    let mut g = base.branch();
    g.add_node("pending").unwrap();
    let cases: [(&[&str], Error); 7] = [
        (&["x", ""], Error::NodeExists("x".into())),
        (&["x", "a", "a"], Error::NodeExists("x".into())),
        (&["x", "x"], Error::NodeExists("x".into())),
        (&["a", "a", "x"], Error::DuplicateNode("a".into())),
        (&["a", "", "a"], Error::EmptyNodeId),
        (&["a", "pending", ""], Error::NodeExists("pending".into())),
        (&["a", "b", "b", "x", ""], Error::DuplicateNode("b".into())),
    ];
    for (ids, expected) in cases {
        assert_eq!(g.add_nodes(ids.iter().copied()), Err(expected), "{ids:?}");
    }
    let tip = g.commit("only the pending node");
    let added: Vec<Arc<str>> = vec!["pending".into()];
    assert_eq!(diff(&base, &tip).unwrap().added_nodes, added);
    assert_eq!(tip.meta().delta.nodes.len(), 1);
}

#[test]
fn rebuilt_ancestors_keep_their_own_storage_bounds() {
    let bounds = |s: &Snapshot| (s.state().bound, s.state().weight_bound);
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1)])
        .unwrap();
    let base = g.commit_at("base", 10).unwrap();
    g.remove_edge("c", "a").unwrap();
    let split = g.commit_at("split", 20).unwrap();
    g.add_nodes((0..10).map(|i| i.to_string())).unwrap();
    let extra = g.commit_at("extra", 30).unwrap();
    // A net-zero commit that still raises both high-water marks.
    g.add_node("temp").unwrap();
    g.add_edge("a", "temp", u64::MAX).unwrap();
    g.remove_node("temp").unwrap();
    let tip = g.commit_at("net zero", 40).unwrap();
    assert!(tip.meta().delta.nodes.is_empty() && tip.meta().delta.edges.is_empty());
    assert_eq!(
        [bounds(&split), bounds(&extra), bounds(&tip)],
        [(3, 1), (13, 1), (14, u64::MAX)]
    );
    let rebuilt = [
        (tip.parent().unwrap(), &extra),
        (tip.ancestor(split.version_id()).unwrap(), &split),
        (tip.as_of(25).unwrap(), &split),
        (extra.parent().unwrap(), &split),
    ];
    for (copy, original) in &rebuilt {
        assert!(copy.same_version(original));
        assert_eq!(bounds(copy), bounds(original));
        assert_eq!(copy.to_bytes(), original.to_bytes());
        assert_eq!(copy.content_digest(), original.content_digest());
    }
    // So an index takes the same decisions for every handle of one version.
    let index = StrongComponents::build_with(&base, UpdatePolicy::Dynamic).unwrap();
    let moved = index.at(&split).unwrap();
    for (copy, _) in &rebuilt[1..] {
        let other = index.at(copy).unwrap();
        assert_eq!(
            (other.mode(), &other.stats().reason),
            (moved.mode(), &moved.stats().reason)
        );
        assert_eq!(other.components(), moved.components());
    }
}

#[test]
fn undirected_edges_are_stored_once_logically_and_self_loops_count_once() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("b", "a", 2).unwrap();
    g.add_edge("c", "c", 0).unwrap();
    assert!(g.add_edge("a", "b", 3).is_err());
    assert!(g.add_edges([("a", "c", 1), ("c", "a", 1)]).is_err());
    let s = g.commit("");
    assert_eq!(s.edge_count(), 2);
    assert!(s.has_edge("a", "b") && s.has_edge("b", "a"));
    assert_eq!(s.weight("a", "b").unwrap(), 2);
    let e: Vec<(String, String, u64)> = s
        .edges()
        .into_iter()
        .map(|(u, v, w)| (u.to_string(), v.to_string(), w))
        .collect();
    assert_eq!(
        e,
        vec![("a".into(), "b".into(), 2), ("c".into(), "c".into(), 0)]
    );
    assert_eq!(s.neighbors("c").unwrap(), vec![("c".into(), 0)]);
    assert_eq!(s.neighbors("b").unwrap(), vec![("a".into(), 2)]);
    let degrees = |s: &Snapshot, n: &str| (s.out_degree(n).unwrap(), s.in_degree(n).unwrap());
    assert_eq!([degrees(&s, "a"), degrees(&s, "c")], [(1, 1), (1, 1)]);
    let t = tokyo();
    assert_eq!(
        [
            degrees(&t, "Tokyo"),
            degrees(&t, "Osaka"),
            degrees(&t, "Fukuoka")
        ],
        [(2, 0), (1, 2), (0, 1)]
    );
    assert_eq!(
        t.in_degree("Kyoto"),
        Err(Error::NodeNotFound("Kyoto".into()))
    );
    let mut g = s.branch();
    g.remove_node("c").unwrap();
    assert_eq!(g.edge_count(), 1);
    g.set_weight("a", "b", 5).unwrap();
    let t = g.commit("");
    assert_eq!(t.weight("b", "a").unwrap(), 5);
    assert_eq!(s.weight("b", "a").unwrap(), 2);
}

#[test]
fn directed_self_loop_and_remove_node_cleans_incident_edges() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "a", 1), ("a", "b", 2), ("c", "a", 3), ("b", "c", 4)])
        .unwrap();
    assert_eq!(g.edge_count(), 4);
    let s = g.commit("");
    let mut g = s.branch();
    g.remove_node("a").unwrap();
    assert_eq!(g.edge_count(), 1);
    g.add_node("a").unwrap();
    let t = g.commit("restored");
    assert_eq!(t.edges(), vec![("b".into(), "c".into(), 4)]);
    assert!(t.neighbors("a").unwrap().is_empty());
    assert!(t.predecessors("a").unwrap().is_empty());
    assert!(t.neighbors("c").unwrap().is_empty());
    assert_eq!(s.edge_count(), 4);
    let d = diff(&s, &t).unwrap();
    assert!(d.removed_nodes.is_empty() && d.added_nodes.is_empty());
    assert_eq!(d.removed_edges.len(), 3);
}

#[test]
fn snapshots_and_indexes_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Snapshot>();
    assert_send_sync::<Graph>();
    assert_send_sync::<ShortestPaths>();
    assert_send_sync::<Components>();
    assert_send_sync::<GraphDiff>();
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// IDs whose UTF-8 order differs from both numeric order and interning order.
fn scrambled_ids(n: usize) -> Vec<String> {
    (0..n).map(|i| ((i * 7919) % 10_007).to_string()).collect()
}

/// Random graph with weights in `0..=2` (many equal distances and zero-weight cycles), plus a
/// huge weight when `wide` so that `u64` distances are not provably safe.
fn tie_heavy(
    directed: bool,
    n: usize,
    m: usize,
    wide: bool,
    rng: &mut u64,
) -> (Graph, Vec<String>) {
    let ids = scrambled_ids(n);
    let mut g = if directed {
        Graph::directed()
    } else {
        Graph::undirected()
    };
    g.add_nodes(ids.iter().map(String::as_str)).unwrap();
    for _ in 0..m {
        let u = (splitmix(rng) % n as u64) as usize;
        let v = (splitmix(rng) % n as u64) as usize;
        if !g.has_edge(&ids[u], &ids[v]) {
            g.add_edge(&ids[u], &ids[v], splitmix(rng) % 3).unwrap();
        }
    }
    if wide && !g.has_edge(&ids[0], &ids[1]) {
        g.add_edge(&ids[0], &ids[1], u64::MAX).unwrap();
    }
    (g, ids)
}

#[test]
fn rank_and_name_tie_orders_and_both_distance_widths_give_identical_labels() {
    use crate::algo::{ByName, ByRank, Work, dijkstra_with};
    let mut rng = 11;
    for round in 0..60 {
        let n = 2 + (splitmix(&mut rng) % 70) as usize;
        let (mut g, ids) = tie_heavy(round % 2 == 0, n, 3 * n, round % 5 == 0, &mut rng);
        let snap = g.commit("random");
        let state = snap.state();
        let names = snap.names();
        let ranks = snap.tie_ranks(true).unwrap();
        for id in ids.iter().take(6) {
            let h = handle(&snap, id);
            let run =
                |labels: crate::Result<crate::slots::PerNode<_, Vec<_>>>| labels.unwrap().values;
            let reference = run(dijkstra_with::<u128, _, _>(
                crate::slots::All(state.bound),
                state,
                false,
                &ByName(&names),
                h,
                None,
                &mut Work::default(),
            ));
            let by_rank = run(dijkstra_with::<u128, _, _>(
                crate::slots::All(state.bound),
                state,
                false,
                &ByRank(&ranks),
                h,
                None,
                &mut Work::default(),
            ));
            assert_eq!(
                reference, by_rank,
                "round {round}: rank order must equal ID order"
            );
            if state.distances_fit_u64() {
                for narrow in [
                    run(dijkstra_with::<u64, _, _>(
                        crate::slots::All(state.bound),
                        state,
                        false,
                        &ByRank(&ranks),
                        h,
                        None,
                        &mut Work::default(),
                    )),
                    run(dijkstra_with::<u64, _, _>(
                        crate::slots::All(state.bound),
                        state,
                        false,
                        &ByName(&names),
                        h,
                        None,
                        &mut Work::default(),
                    )),
                ] {
                    assert_eq!(
                        reference, narrow,
                        "round {round}: u64 arithmetic must be exact"
                    );
                }
            } else {
                assert!(round % 5 == 0, "only rounds with a huge weight need u128");
            }
        }
    }
}

#[test]
fn incremental_advance_is_identical_with_and_without_a_covering_rank_table() {
    let mut rng = 5;
    for round in 0..40 {
        let n = 3 + (splitmix(&mut rng) % 50) as usize;
        let (mut g, ids) = tie_heavy(round % 2 == 1, n, 2 * n, round % 4 == 0, &mut rng);
        let base = g.commit("base");
        let src = ids[(splitmix(&mut rng) % n as u64) as usize].clone();
        let paths = ShortestPaths::build(&base, &src).unwrap();
        // New identifiers make the cached table too short for the target, so the first
        // advance compares names; a fresh build then caches a covering table.
        let mut w = base.branch();
        let fresh: Vec<String> = (0..3).map(|k| format!("~new{round}-{k}")).collect();
        w.add_nodes(fresh.iter().map(String::as_str)).unwrap();
        let all: Vec<&str> = ids.iter().chain(&fresh).map(String::as_str).collect();
        for _ in 0..(n / 2 + 4) {
            let u = all[(splitmix(&mut rng) % all.len() as u64) as usize];
            let v = all[(splitmix(&mut rng) % all.len() as u64) as usize];
            if !w.has_edge(u, v) {
                w.add_edge(u, v, splitmix(&mut rng) % 3).unwrap();
            }
        }
        let target = w.commit("insertions");
        assert!(target.tie_ranks(false).is_none(), "round {round}");
        let by_name = paths.at(&target).unwrap();
        assert_eq!(by_name.mode(), UpdateMode::Incremental);
        let rebuilt = ShortestPaths::build(&target, &src).unwrap();
        assert!(target.tie_ranks(false).is_some(), "round {round}");
        let by_rank = paths.at(&target).unwrap();
        assert_eq!(
            by_name.stats(),
            by_rank.stats(),
            "round {round}: same schedule, same work"
        );
        for id in &all {
            assert_eq!(
                by_name.distance_to(id).unwrap(),
                by_rank.distance_to(id).unwrap()
            );
            assert_eq!(
                by_name.distance_to(id).unwrap(),
                rebuilt.distance_to(id).unwrap()
            );
            assert_eq!(
                by_name.path_to(id).unwrap(),
                by_rank.path_to(id).unwrap(),
                "round {round}: {id}"
            );
        }
    }
}

#[test]
fn u64_distances_are_used_only_when_provably_safe() {
    let third = u64::MAX / 3; // 3 * third == u64::MAX
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", third), ("b", "c", third)]).unwrap();
    let fits = g.commit("fits");
    assert!(fits.state().distances_fit_u64());
    let p = ShortestPaths::build(&fits, "a").unwrap();
    assert_eq!(p.distance_to("c").unwrap(), Some(2 * third as u128));
    g.set_weight("a", "b", third + 1).unwrap();
    let wide = g.commit("wide");
    assert!(!wide.state().distances_fit_u64());
    g.set_weight("a", "b", 1).unwrap();
    g.remove_edge("b", "c").unwrap();
    let later = g.commit("smaller weights");
    assert!(
        !later.state().distances_fit_u64(),
        "the weight bound never decreases along history"
    );
    let mut h = later.branch();
    h.add_edge("b", "c", u64::MAX).unwrap();
    let q = p.at(&h.commit("huge")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Rebuild);
    assert_eq!(q.distance_to("c").unwrap(), Some(1 + u64::MAX as u128));
}

#[test]
fn every_error_has_a_binding_class_and_a_specific_message() {
    use crate::ErrorKind::{InvalidValue, NotFound, Overflow};
    let cases = [
        (Error::EmptyNodeId, InvalidValue, "nonempty"),
        (
            Error::NodeExists("a".into()),
            InvalidValue,
            "node \"a\" already exists",
        ),
        (
            Error::EdgeExists("a".into(), "b".into()),
            InvalidValue,
            "edge (\"a\", \"b\") already exists",
        ),
        (
            Error::NodeNotFound("a".into()),
            NotFound,
            "node \"a\" not found",
        ),
        (
            Error::EdgeNotFound("a".into(), "b".into()),
            NotFound,
            "edge (\"a\", \"b\") not found",
        ),
        (
            Error::DuplicateNode("a".into()),
            InvalidValue,
            "\"a\" appears more than once",
        ),
        (
            Error::DuplicateEdge("a".into(), "b".into()),
            InvalidValue,
            "(\"a\", \"b\") appears more than once",
        ),
        (
            Error::UnrelatedLineage,
            InvalidValue,
            "unrelated version lineages",
        ),
        (
            Error::NotDescendant {
                from: "1:3".into(),
                to: "1:2".into(),
            },
            InvalidValue,
            "version 1:2 is not a descendant of version 1:3",
        ),
        (
            Error::NotInHistory {
                version: "1:2".into(),
                snapshot: "1:3".into(),
            },
            InvalidValue,
            "version 1:2 is neither an ancestor of version 1:3 nor merged into its history",
        ),
        (Error::RequiresUndirected, InvalidValue, "undirected graphs"),
        (
            Error::SourceMissing("s".into()),
            InvalidValue,
            "source node \"s\" does not exist",
        ),
        (
            Error::SourceMismatch {
                left: "a".into(),
                right: "b".into(),
            },
            InvalidValue,
            "different sources (\"a\" vs \"b\")",
        ),
        (Error::Overflow("distance"), Overflow, "distance overflow"),
        (
            Error::CapacityExceeded,
            Overflow,
            "too many distinct node identifiers",
        ),
        (
            Error::algorithm("bad state"),
            InvalidValue,
            "algorithm error: bad state",
        ),
        (
            Error::DirectionMismatch,
            InvalidValue,
            "different directions",
        ),
        (
            Error::IndexMismatch("different sinks".into()),
            InvalidValue,
            "indexes do not match: different sinks",
        ),
        (Error::RequiresDirected, InvalidValue, "directed graphs"),
        (
            Error::NotAcyclic {
                cycle: vec!["a".into(), "b".into(), "a".into()],
            },
            InvalidValue,
            "directed cycle: \"a\" -> \"b\" -> \"a\"",
        ),
        (
            Error::InvalidFormat("truncated".into()),
            InvalidValue,
            "invalid serialized snapshot: truncated",
        ),
        (
            Error::MergeConflict(vec![
                crate::Conflict::Edge {
                    u: "a".into(),
                    v: "b".into(),
                    base: Some(1),
                    ours: Some(2),
                    theirs: None,
                };
                5
            ]),
            InvalidValue,
            "5 merge conflict(s): edge (\"a\", \"b\") is 2 here, but the change goes from 1 to \
             absent; edge",
        ),
        (
            Error::AttributeNotFound {
                target: crate::AttrTarget::Edge("a".into(), "b".into()),
                key: "k".into(),
            },
            NotFound,
            "edge (\"a\", \"b\") has no attribute \"k\"",
        ),
        (
            Error::DuplicateAttribute {
                target: crate::AttrTarget::Node("a".into()),
                key: "k".into(),
            },
            InvalidValue,
            "attribute \"k\" of node \"a\" appears more than once",
        ),
        (
            Error::NegativeCycle(vec!["a".into(), "b".into(), "a".into()]),
            InvalidValue,
            "negative cost: \"a\" -> \"b\" -> \"a\"",
        ),
        (
            Error::ReplayConflict {
                version: "1:4".into(),
                conflicts: vec![crate::Conflict::NodeInUse {
                    node: "a".into(),
                    edges: vec![("a".into(), "b".into())],
                }],
            },
            InvalidValue,
            "version 1:4 does not apply on the new base: 1 conflict(s): node \"a\" cannot be removed",
        ),
        (
            Error::Io {
                path: "/r".into(),
                message: "denied".into(),
                raw_os_error: None,
            },
            crate::ErrorKind::Io,
            "/r: denied",
        ),
        (
            Error::Locked("/r/refs/main.lock".into()),
            crate::ErrorKind::Io,
            "main.lock is locked by another writer",
        ),
        (
            Error::CommitNotFound("ab".into()),
            NotFound,
            "commit ab is not in the repository",
        ),
        (
            Error::RefNotFound("main".into()),
            NotFound,
            "no ref named \"main\"",
        ),
        (
            Error::RefConflict {
                name: "main".into(),
                expected: None,
                actual: Some("ab".into()),
            },
            InvalidValue,
            "ref \"main\" holds ab instead of no commit",
        ),
        (
            Error::NotFastForward {
                name: "main".into(),
                current: "ab".into(),
                new: "cd".into(),
            },
            InvalidValue,
            "not a fast-forward",
        ),
        (
            Error::PushRejected {
                name: "main".into(),
                reason: "no".into(),
            },
            InvalidValue,
            "the server refuses to move ref \"main\": no",
        ),
        (
            Error::RequiresSimpleGraph,
            InvalidValue,
            "its parallel edges (add_parallel_edge, remove_parallel_edge, set_parallel_edge)",
        ),
        (
            Error::RequiresMultigraph,
            InvalidValue,
            "only defined for multigraphs",
        ),
        (
            Error::ParallelEdgeExists {
                u: "a".into(),
                v: "b".into(),
                key: "k".into(),
            },
            InvalidValue,
            "parallel edge (\"a\", \"b\") with key \"k\" already exists",
        ),
        (
            Error::ParallelEdgeNotFound {
                u: "a".into(),
                v: "b".into(),
                key: "k".into(),
            },
            NotFound,
            "parallel edge (\"a\", \"b\") with key \"k\" not found",
        ),
    ];
    for (err, kind, message) in cases {
        assert_eq!(err.kind(), kind, "{err:?}");
        assert!(err.to_string().contains(message), "{err}");
        assert!(!err.to_string().contains('\n'), "{err}");
        let dynamic: &dyn std::error::Error = &err;
        assert!(dynamic.source().is_none());
    }
}

#[test]
fn components_expose_their_version_and_share_storage_only_when_incremental() {
    let mut g = Graph::undirected();
    let ids: Vec<String> = (0..3_000).map(|i| format!("n{i:05}")).collect();
    g.add_nodes(ids.iter().map(String::as_str)).unwrap();
    for pair in ids.chunks(2) {
        g.add_edge(&pair[0], &pair[1], 1).unwrap();
    }
    let base = g.commit("pairs");
    let comps = connectivity(&base).unwrap();
    assert_eq!(comps.component_count(), 1_500);
    assert_eq!(comps.version_id(), base.version_id());
    assert!(comps.snapshot().same_version(&base));
    assert!(format!("{comps:?}").contains("component_count: 1500"));

    let mut grow = base.branch();
    grow.add_edge("n00001", "n00002", 1).unwrap();
    let merged = comps.at(&grow.commit("merge two pairs")).unwrap();
    assert_eq!(merged.mode(), UpdateMode::Incremental);
    assert_eq!(merged.component_count(), 1_499);
    let shared = merged.storage_sharing(&comps);
    assert!(
        shared.leaves > 90 && shared.leaves - shared.shared_leaves <= 2,
        "{shared:?}"
    );
    assert!(merged.stats().copied_blocks <= 6, "{:?}", merged.stats());

    let mut cut = base.branch();
    cut.remove_edge("n00000", "n00001").unwrap();
    let rebuilt = comps.at(&cut.commit("split a pair")).unwrap();
    assert_eq!(rebuilt.mode(), UpdateMode::Rebuild);
    assert_eq!(rebuilt.component_count(), 1_501);
    assert_eq!(rebuilt.storage_sharing(&comps).shared_leaves, 0);
}

/// Applies one random valid edit (never removing `keep`); weights 0..=3 create many ties.
fn random_edit(rng: &mut u64, g: &mut Graph, ids: &[String], keep: &str) {
    loop {
        let u = &ids[(splitmix(rng) % ids.len() as u64) as usize];
        let v = &ids[(splitmix(rng) % ids.len() as u64) as usize];
        let ok = match splitmix(rng) % 8 {
            0 if u != keep && g.has_node(u) => g.remove_node(u).is_ok(),
            1 if !g.has_node(u) => g.add_node(u).is_ok(),
            2 | 3 if g.has_edge(u, v) => g.remove_edge(u, v).is_ok(),
            4 | 5 if g.has_edge(u, v) => g.set_weight(u, v, splitmix(rng) % 4).is_ok(),
            _ if g.has_node(u) && g.has_node(v) && !g.has_edge(u, v) => {
                g.add_edge(u, v, splitmix(rng) % 4).is_ok()
            }
            _ => false,
        };
        if ok {
            return;
        }
    }
}

fn assert_same_index(a: &ShortestPaths, b: &ShortestPaths, ids: &[String], ctx: &str) {
    for id in ids {
        assert_eq!(a.distance_to(id).ok(), b.distance_to(id).ok(), "{ctx} {id}");
        assert_eq!(a.path_to(id).ok(), b.path_to(id).ok(), "{ctx} {id}");
    }
    let (x, y) = (a.stats(), b.stats());
    assert_eq!(
        (
            x.mode,
            &x.reason,
            x.scanned_edges,
            x.successful_relaxations,
            x.changed_labels,
            x.seed_checks,
            x.heap_pushes,
            x.heap_pops,
            x.invalidated_labels
        ),
        (
            y.mode,
            &y.reason,
            y.scanned_edges,
            y.successful_relaxations,
            y.changed_labels,
            y.seed_checks,
            y.heap_pushes,
            y.heap_pops,
            y.invalidated_labels
        ),
        "{ctx}"
    );
}

/// Independent oracle: Bellman-Ford over the version's edge list (both orientations of an
/// undirected edge, arcs reversed for a reverse index).
fn bellman_ford(
    snap: &Snapshot,
    root: &str,
    direction: Direction,
) -> std::collections::BTreeMap<String, Option<u128>> {
    let reverse = direction == Direction::Reverse && snap.is_directed();
    let mut arcs = Vec::new();
    for (u, v, w) in snap.edges() {
        let (u, v) = (u.to_string(), v.to_string());
        if !snap.is_directed() {
            arcs.push((v.clone(), u.clone(), w));
        }
        arcs.push(if reverse { (v, u, w) } else { (u, v, w) });
    }
    let mut dist: std::collections::BTreeMap<String, Option<u128>> =
        snap.nodes().iter().map(|n| (n.to_string(), None)).collect();
    dist.insert(root.to_string(), Some(0));
    for _ in 0..dist.len() {
        let mut changed = false;
        for (u, v, w) in &arcs {
            if let Some(du) = dist[u] {
                let nd = du + u128::from(*w);
                if dist[v].is_none_or(|dv| nd < dv) {
                    dist.insert(v.clone(), Some(nd));
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    dist
}

#[test]
fn dense_and_path_copied_updates_are_identical() {
    let mut rng = 77;
    for directed in [true, false] {
        for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
            for direction in [Direction::Forward, Direction::Reverse] {
                let opts = SsspOptions::new()
                    .with_policy(policy)
                    .with_direction(direction);
                let (mut g, ids) = tie_heavy(directed, 40, 90, false, &mut rng);
                let keep = ids[0].clone();
                let base = g.commit("base");
                let root = ShortestPaths::build_with(&base, &keep, opts).unwrap();
                let mut history = vec![(base, root)];
                for step in 0..120 {
                    let pick = (splitmix(&mut rng) % history.len() as u64) as usize;
                    let (parent, prior) = history[pick].clone();
                    let mut w = parent.branch();
                    for _ in 0..1 + splitmix(&mut rng) % 3 {
                        random_edit(&mut rng, &mut w, &ids, &keep);
                    }
                    let v = w.commit("");
                    let sparse = prior.at_with_threshold(&v, usize::MAX).unwrap();
                    let dense = prior.at_with_threshold(&v, 0).unwrap();
                    // A switch after a few writes hands a half-settled update to the build's
                    // loop.
                    let switch = 1 + (splitmix(&mut rng) % 6) as usize;
                    let mid = prior.at_with_threshold(&v, switch).unwrap();
                    let ctx =
                        format!("{directed} {policy} {direction} step {step} switch {switch}");
                    assert_same_index(&sparse, &dense, &ids, &ctx);
                    assert_same_index(&sparse, &mid, &ids, &ctx);
                    assert!(!sparse.stats().densified, "{ctx}");
                    let oracle = bellman_ford(&v, &keep, direction);
                    for (id, d) in &oracle {
                        assert_eq!(mid.distance_to(id).unwrap(), *d, "{ctx} {id}");
                    }
                    if sparse.mode() == UpdateMode::Incremental {
                        assert!(dense.stats().densified, "{ctx}");
                        assert_eq!(
                            mid.stats().densified,
                            sparse.stats().successful_relaxations
                                + sparse.stats().invalidated_labels
                                >= switch as u64,
                            "{ctx}: {:?}",
                            sparse.stats()
                        );
                        // Dense results re-share every unchanged block, so never less sharing.
                        let (s, d) = (sparse.label_sharing(&prior), dense.label_sharing(&prior));
                        assert!(d.shared_leaves >= s.shared_leaves, "{ctx}: {s:?} vs {d:?}");
                    }
                    assert_eq!(sparse.at(&v).unwrap().distances(), dense.distances());
                    history.push((v, sparse));
                }
            }
        }
    }
}

#[test]
fn copied_blocks_count_every_allocated_label_trie_node() {
    // s alone (handle 0), then 1,024 more nodes and the edge s - "1023": the new label sits at
    // handle 1,024, beyond the capacity of the parent's trie, which grows a root above the old
    // one and allocates a branch and a leaf. Then s - "39": handle 40 lies in a leaf that does
    // not exist yet, under the copied root and branch.
    let mut g = Graph::undirected();
    g.add_node("s").unwrap();
    let a = g.commit("s");
    let ids: Vec<String> = (0..1024).map(|i| i.to_string()).collect();
    g.add_nodes(&ids).unwrap();
    g.add_edge("s", "1023", 1).unwrap();
    let b = g.commit("far node");
    g.add_edge("s", "39", 1).unwrap();
    let c = g.commit("new leaf");
    for (from, to, expected) in [(&a, &b, 3), (&b, &c, 3)] {
        let index = ShortestPaths::build(from, "s").unwrap();
        let sparse = index.at_with_threshold(to, usize::MAX).unwrap();
        let dense = index.at_with_threshold(to, 0).unwrap();
        assert!(!sparse.stats().densified && dense.stats().densified);
        for moved in [&sparse, &dense] {
            assert_eq!(moved.stats().copied_blocks, expected, "{:?}", moved.stats());
            // One new leaf; every leaf of the parent is still shared.
            let report = moved.label_sharing(&index);
            assert_eq!(report.leaves, report.shared_leaves + 1, "{report:?}");
            assert_eq!(
                index.label_sharing(moved).shared_leaves,
                index.label_sharing(moved).leaves
            );
        }
    }
}

#[test]
fn densified_updates_keep_untouched_label_blocks_shared() {
    // Two 6,000-node chains from the root; a cheaper first arc improves every label of the first
    // chain (more than the 4,096-label dense threshold) and none of the second.
    let mut g = Graph::directed();
    let a: Vec<String> = (0..6_000).map(|i| format!("a{i:05}")).collect();
    let b: Vec<String> = (0..6_000).map(|i| format!("b{i:05}")).collect();
    g.add_node("root").unwrap();
    g.add_nodes(a.iter().chain(&b).map(String::as_str)).unwrap();
    let mut edges = vec![
        ("root".to_string(), a[0].clone(), 10),
        ("root".to_string(), b[0].clone(), 1),
    ];
    for chain in [&a, &b] {
        edges.extend(chain.windows(2).map(|p| (p[0].clone(), p[1].clone(), 1)));
    }
    g.add_edges(edges.iter().map(|(u, v, w)| (u.as_str(), v.as_str(), *w)))
        .unwrap();
    let base = g.commit("two chains");
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        let p = ShortestPaths::build_with(&base, "root", SsspOptions::new().with_policy(policy))
            .unwrap();
        let mut w = base.branch();
        w.set_weight("root", &a[0], 2).unwrap();
        let q = p.at(&w.commit("cheaper")).unwrap();
        let s = q.stats();
        assert_eq!(s.mode, UpdateMode::Incremental);
        assert!(s.densified, "{s:?}");
        assert_eq!(s.changed_labels, 6_000);
        assert_eq!(q.distance_to(&a[5_999]).unwrap(), Some(2 + 5_999));
        assert_eq!(q.distance_to(&b[5_999]).unwrap(), Some(1 + 5_999));
        // Handles of the b chain were interned after the a chain: its leaves are untouched.
        let sharing = q.label_sharing(&p);
        let b_leaves = 6_000 / 32;
        assert!(sharing.shared_leaves >= b_leaves, "{sharing:?}");
        assert!(
            sharing.leaves - sharing.shared_leaves <= 6_000 / 32 + 2,
            "{sharing:?}"
        );
        assert_eq!(p.diff(&q).unwrap().len(), 6_000);
    }
}

/// Two lineages with equal histories, the second of which gave its handles in another order.
struct Lineages {
    graphs: [Graph; 2],
    tips: [Snapshot; 2],
    /// Number of the next ID that no version has.
    unused: usize,
}

impl Lineages {
    fn new(graph: impl Fn() -> Graph) -> Self {
        let mut graphs = [graph(), graph()];
        let tips = graphs.each_mut().map(|g| g.commit("empty"));
        Lineages {
            graphs,
            tips,
            unused: 0,
        }
    }

    /// Commits the same `edits` on both. What one does may depend on its random numbers and on the
    /// content of the graph.
    fn commit(&mut self, rng: &mut u64, edits: u64, edit: impl Fn(&mut u64, &mut Graph)) {
        let seed = splitmix(rng);
        self.tips = self.graphs.each_mut().map(|g| {
            let mut rng = seed;
            for _ in 0..edits {
                edit(&mut rng, g);
            }
            g.commit("")
        });
        assert_eq!(self.tips[0].commit_id(), self.tips[1].commit_id());
    }

    /// A branch of both that nobody keeps. On the second one it interns `ids` in this order, and
    /// `unused` IDs that no version has.
    fn discard<'a>(&mut self, ids: impl IntoIterator<Item = &'a String>, unused: usize) {
        self.tips[0].branch().commit("discarded");
        let mut branch = self.tips[1].branch();
        for id in ids {
            if !branch.has_node(id) {
                branch.add_node(id).unwrap();
            }
        }
        for _ in 0..unused {
            branch.add_node(&format!("x{}", self.unused)).unwrap();
            self.unused += 1;
        }
        branch.commit("discarded");
    }
}

/// One kind of index on both lineages.
struct Twins {
    name: String,
    advance: Advance,
}

/// Moves both indexes to the last versions and compares them: how they got there, and why. The text
/// names the step in the message of a failure.
type Advance = Box<dyn FnMut(&Lineages, &str) -> (UpdateMode, Option<String>)>;

/// Follows an index on both lineages. `report` gives how it was made, why, and as a text its
/// answers and all counters but `copied_blocks`, which describes the storage.
fn twins<I: 'static>(
    name: String,
    on: &Lineages,
    build: impl Fn(&Snapshot) -> crate::Result<I>,
    advance: impl Fn(&I, &Snapshot) -> crate::Result<I> + 'static,
    report: impl Fn(&I) -> (UpdateMode, Option<String>, String) + 'static,
) -> Twins {
    // Reasons name versions, whose IDs begin with the number of the lineage.
    let versions = on.tips.each_ref().map(|s| {
        let id = s.version_id().to_string();
        format!("version {}:", id.split(':').next().unwrap())
    });
    let mut pair = on.tips.each_ref().map(|s| build(s).unwrap());
    let same = move |pair: &[I; 2], ctx: &str| {
        let [a, b] = [0, 1].map(|i| {
            let (mode, reason, text) = report(&pair[i]);
            let neutral = |text: String| text.replace(&versions[i], "version ");
            (mode, reason.map(neutral), neutral(text))
        });
        assert_eq!(a, b, "{ctx}");
        (a.0, a.1)
    };
    same(&pair, &format!("{name}: build"));
    let kind = name.clone();
    let advance = move |on: &Lineages, step: &str| {
        for (index, target) in pair.iter_mut().zip(&on.tips) {
            *index = advance(index, target).unwrap();
        }
        same(&pair, &format!("{kind}: {step}"))
    };
    Twins {
        name,
        advance: Box::new(advance),
    }
}

/// Count work from the shape of the edit, not from a successful update's counters.
#[test]
fn every_budget_up_to_one_more_than_the_update_needs() {
    macro_rules! sweep {
        ($base:expr, $target:expr, $build:expr, $(via $via:expr,)? $reason:literal,
         [$($field:ident: $units:expr $(; extra $extra:expr)?),+], $($answer:ident),+) => {{
            let build = $build;
            let old = build(&$base).unwrap();
            $(let old = old.at(&$via).unwrap();)?
            let fresh = build(&$target).unwrap();
            let needed: u64 = 0 $(+ $units)+;
            for limit in 0..=needed + 1 {
                crate::order::EXACT.set(Some(limit));
                let got = old.at(&$target).unwrap();
                crate::order::EXACT.set(None);
                let stats = got.stats();
                if limit < needed {
                    assert_eq!(stats.mode, UpdateMode::Rebuild, "{limit}/{needed}: {stats:?}");
                    assert!(stats.reason.as_deref().unwrap().contains($reason), "{stats:?}");
                } else {
                    assert_eq!(stats.mode, UpdateMode::Incremental, "{limit}/{needed}: {stats:?}");
                    assert_eq!(stats.reason, None);
                    $(assert_eq!(stats.$field, $units $(+ $extra)?);)+
                }
                $(assert_eq!(got.$answer(), fresh.$answer(), "{limit}/{needed}: {stats:?}");)+
            }
        }};
    }

    let mut rng = 857;
    let dynamic = UpdatePolicy::Dynamic;
    for _ in 0..64 / ONE_IN {
        let n = 3 + splitmix(&mut rng) % 8;
        let ids: Vec<_> = (0..n).map(|i| i.to_string()).collect();
        let last = ids.last().unwrap();
        let mut g = Graph::directed();
        g.add_nodes(&ids).unwrap();
        g.add_nodes(["s", "t"]).unwrap();
        for pair in ids.windows(2) {
            g.add_edge(&pair[0], &pair[1], 1 + splitmix(&mut rng) % 9)
                .unwrap();
        }
        let path = g.commit("path");
        let mut g = path.branch();
        g.add_edge(last, "0", 1).unwrap();
        let cycle = g.commit("close cycle");
        // One entry at each end, then the whole cycle in both directions.
        // Rebuilding both boundary lists after the merge is outside the search budget.
        sweep!(path, cycle, StrongComponents::build, "ordered searches",
            [scanned_edges: 2 + 2 * n; extra 2 * n], components, is_acyclic);

        let mut g = path.branch();
        g.add_edge("s", "0", 1).unwrap();
        let extended = g.commit("grow source side");
        // Build and then visit each residual list: n incoming and n-1 outgoing arcs.
        sweep!(path, extended, |s| MaxFlow::build_with(s, "s", "t", dynamic),
            "side exceeded its budget", [scanned_edges: 2 * (2 * n - 1)], value, source_side);
        let mut g = path.branch();
        g.remove_edge("0", "1").unwrap();
        let isolated = g.commit("cut the entire flow");
        // Pull back from the sink, building and visiting one entry at the cut
        // and two per interior node. The final level search sees no edges.
        sweep!(path, isolated, |s| MaxFlow::build_with(s, "0", last, dynamic),
            "flow repairs searched", [scanned_edges: 2 + 4 * (n - 3)], value, source_side);

        let k = 2 + splitmix(&mut rng) % (n - 2);
        let mut g = path.branch();
        g.add_edge("0", &ids[k as usize], 1).unwrap();
        let shortcut = g.commit("move suffix");
        sweep!(path, shortcut, |s| Dominators::build(s, "0"), "adjacency entries and node writes",
            [scanned_edges: n - k - 1, moved_nodes: n - k], tree);
        // A merged component has no certificate. After removing the shortcut
        // the two searches can meet only along the original k arcs.
        let mut g = shortcut.branch();
        g.add_edge(last, "0", 1).unwrap();
        let merged = g.commit("merge components");
        let mut g = merged.branch();
        g.remove_edge("0", &ids[k as usize]).unwrap();
        let bypass = g.commit("remove shortcut");
        sweep!(shortcut, bypass, |s| StrongComponents::build_with(s, dynamic), via merged,
            "search for another path", [scanned_edges: k], components, is_acyclic);
        let mut g = path.branch();
        g.remove_edge(&ids[k as usize - 1], &ids[k as usize])
            .unwrap();
        let cut = g.commit("lose suffix");
        let options = SsspOptions::new().with_policy(dynamic);
        sweep!(path, cut, |s| ShortestPaths::build_with(s, "0", options),
            "more than half", [invalidated_labels: n - k], distances, tree);

        let mut g = Graph::undirected();
        g.add_nodes(&ids).unwrap();
        for pair in ids.windows(2) {
            g.add_edge(&pair[0], &pair[1], 1).unwrap();
        }
        g.add_edge(last, "0", 1).unwrap();
        let ring = g.commit("ring");
        let mut g = ring.branch();
        g.remove_edge(last, "0").unwrap();
        let opened = g.commit("open ring");
        // Each node loses a core level: count support, propagate, then restore order.
        sweep!(ring, opened, |s| CoreNumbers::build_with(s, dynamic), "core maintenance",
            [scanned_edges: 3 * 2 * n, relabeled_nodes: 0], core_numbers);
        let mut g = opened.branch();
        g.remove_edge("0", "1").unwrap();
        let isolated = g.commit("detach a leaf");
        // Alternate one entry from each side until the leaf is exhausted.
        sweep!(opened, isolated, |s| SpanningForest::build_with(s, dynamic),
            "spanning forest maintenance", [scanned_edges: 2, tree_steps: 0], edges);
        let mut g = ring.branch();
        g.add_nodes(["a", "b"]).unwrap();
        let mut degrees = [1u64; 2]; // Include the new edge.
        for id in &ids {
            for (i, end) in ["a", "b"].iter().enumerate() {
                if id == "0" || splitmix(&mut rng).is_multiple_of(2) {
                    g.add_edge(end, id, 1).unwrap();
                    degrees[i] += 1;
                }
            }
        }
        let base = g.commit("two neighborhoods");
        let mut g = base.branch();
        g.add_edge("a", "b", 1).unwrap();
        let joined = g.commit("close triangles");
        sweep!(base, joined, Triangles::build, "more than twice the graph",
            [scanned_edges: degrees[0].min(degrees[1])], node_triangles, triangle_count);

        // Both paths have a unique center. Read up through both roots and reverse
        // the shorter climb, excluding the link that joins the trees.
        let depths = [1 + splitmix(&mut rng) % 5, 1 + splitmix(&mut rng) % 5];
        let mut g = Graph::undirected();
        for (prefix, depth) in ["a", "b"].into_iter().zip(depths) {
            g.add_nodes((0..=2 * depth).map(|i| format!("{prefix}{i}")))
                .unwrap();
            for i in 0..2 * depth {
                g.add_edge(&format!("{prefix}{i}"), &format!("{prefix}{}", i + 1), 1)
                    .unwrap();
            }
        }
        let forest = g.commit("two paths");
        let mut g = forest.branch();
        g.add_edge("a0", "b0", 1).unwrap();
        let joined = g.commit("join paths");
        sweep!(forest, joined, SpanningForest::build, "spanning forest maintenance",
            [tree_steps: depths[0] + depths[1] + 2 + depths[0].min(depths[1])], edges);
    }
}

/// What [`twins`] compares of an index with `stats()`, and these answers.
macro_rules! report {
    ($($answer:ident),*) => {
        |index| {
            let mut stats = index.stats().clone();
            stats.copied_blocks = 0;
            let text = format!("{stats:?} {:?}", ($(index.$answer(),)*));
            (stats.mode, stats.reason, text)
        }
    };
}

/// Every index of a graph algorithm. `root` and `sink` always exist.
fn graph_twins(on: &Lineages, [root, sink]: [&str; 2]) -> Vec<Twins> {
    let directed = on.tips[0].is_directed();
    let mut out = Vec::new();
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        let name = |kind: &str| format!("{kind}, {policy}, directed: {directed}");
        let weak = ConnectivityOptions::new()
            .with_policy(policy)
            .with_weak(directed);
        out.push(twins(
            name("Components"),
            on,
            |s| Components::build_with(s, weak),
            Components::at,
            report!(components),
        ));
        if directed {
            out.push(twins(
                name("StrongComponents"),
                on,
                |s| StrongComponents::build_with(s, policy),
                StrongComponents::at,
                report!(components, is_acyclic),
            ));
        } else {
            out.push(twins(
                name("Triangles"),
                on,
                |s| Triangles::build_with(s, policy),
                Triangles::at,
                report!(triangle_count),
            ));
            out.push(twins(
                name("CoreNumbers"),
                on,
                |s| CoreNumbers::build_with(s, policy),
                CoreNumbers::at,
                report!(core_numbers),
            ));
            out.push(twins(
                name("SpanningForest"),
                on,
                |s| SpanningForest::build_with(s, policy),
                SpanningForest::at,
                report!(edges),
            ));
        }
        out.push(twins(
            name("MaxFlow"),
            on,
            |s| MaxFlow::build_with(s, root, sink, policy),
            MaxFlow::at,
            report!(value, source_side),
        ));
        out.push(twins(
            name("Dominators"),
            on,
            |s| Dominators::build_with(s, root, policy),
            Dominators::at,
            report!(reachable_count),
        ));
        for direction in [Direction::Forward, Direction::Reverse] {
            let options = SsspOptions::new()
                .with_policy(policy)
                .with_direction(direction);
            out.push(twins(
                format!("{} {direction}", name("ShortestPaths")),
                on,
                |s| ShortestPaths::build_with(s, root, options),
                ShortestPaths::at,
                report!(distances, tree),
            ));
        }
    }
    out.push(twins(
        format!("PageRankIndex, directed: {directed}"),
        on,
        |s| PageRankIndex::build(s, 0.85, 1e-4),
        PageRankIndex::at,
        |index| {
            let answers = (index.stats(), index.scores(), index.error_bound());
            (index.mode(), index.stats().reason, format!("{answers:?}"))
        },
    ));
    let degree = |s: &Snapshot, id: &str| Ok::<_, Error>(Value::Int(s.neighbors(id)?.len() as i64));
    out.push(twins(
        format!("LocalIndex, directed: {directed}"),
        on,
        move |s| LocalIndex::build(s, 1, degree),
        move |index, s| index.at(s, degree),
        |index| {
            let text = format!("{:?} {:?}", index.stats(), index.values());
            (index.mode(), None, text)
        },
    ));
    out
}

/// The numbers `0..n` in a random order.
fn shuffled(rng: &mut u64, n: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        order.swap(i, (splitmix(rng) % (i as u64 + 1)) as usize);
    }
    order
}

/// A random edit that keeps the first two IDs.
fn twin_edit(rng: &mut u64, g: &mut Graph, ids: &[String]) {
    loop {
        let [i, j] = [(); 2].map(|()| (splitmix(rng) % ids.len() as u64) as usize);
        let (u, v, w) = (&ids[i], &ids[j], splitmix(rng) % 4);
        let ok = match (splitmix(rng) % 8, g.has_edge(u, v)) {
            (0, _) => i > 1 && g.has_node(u) && g.remove_node(u).is_ok(),
            (1, _) => !g.has_node(u) && g.add_node(u).is_ok(),
            (2 | 3, true) => g.remove_edge(u, v).is_ok(),
            (_, true) => g.set_weight(u, v, w).is_ok(),
            (_, false) => g.has_node(u) && g.has_node(v) && g.add_edge(u, v, w).is_ok(),
        };
        if ok {
            return;
        }
    }
}

/// Two lineages of a random graph of some of the returned IDs, among them the first two.
fn random_lineages(rng: &mut u64, directed: bool) -> (Lineages, Vec<String>) {
    let n = 6 + (splitmix(rng) % 30) as usize;
    let ids = scrambled_ids(n);
    let order = shuffled(rng, n);
    let mut on = Lineages::new(|| Graph::new(directed));
    on.discard(order[..n / 2].iter().map(|&i| &ids[i]), n);
    on.commit(rng, 1, |rng, g| {
        for (i, id) in ids.iter().enumerate() {
            if i < 2 || !splitmix(rng).is_multiple_of(4) {
                g.add_node(id).unwrap();
            }
        }
        for _ in 0..n as u64 + splitmix(rng) % (2 * n as u64) {
            let [u, v] = [(); 2].map(|()| &ids[(splitmix(rng) % n as u64) as usize]);
            if g.has_node(u) && g.has_node(v) && !g.has_edge(u, v) {
                g.add_edge(u, v, splitmix(rng) % 4).unwrap();
            }
        }
    });
    on.discard(order.iter().map(|&i| &ids[i]), n);
    (on, ids)
}

/// What an index decides, counts and names in its reasons follows its version and the history of
/// that. A discarded branch that interned the IDs in another order, and more of them, changes
/// the handles behind them and the length of every dense array, and nothing else.
#[test]
fn indexes_do_the_same_work_whatever_discarded_branches_interned() {
    let mut rng = 532;
    let mut exhausted = std::collections::BTreeSet::new();
    for round in 0..64 {
        // Budgets that updates of small graphs can exhaust.
        crate::order::LEAST.set([None, Some(0), Some(8), Some(24)][round % 4]);
        let (mut on, ids) = random_lineages(&mut rng, round % 8 < 4);
        let mut indexes = graph_twins(&on, [&ids[0], &ids[1]]);
        for step in 0..25 {
            for _ in 0..1 + splitmix(&mut rng) % 2 {
                let edits = 1 + splitmix(&mut rng) % [3, 9, 2 * ids.len() as u64][step % 3];
                on.commit(&mut rng, edits, |rng, g| twin_edit(rng, g, &ids));
            }
            if step % 5 == 0 {
                on.discard([], ids.len());
            }
            for index in &mut indexes {
                let (_, reason) = (index.advance)(&on, &format!("round {round}, step {step}"));
                let out_of_budget = ["exceeded", "more than twice the graph"];
                if reason.is_some_and(|r| out_of_budget.iter().any(|o| r.contains(o))) {
                    exhausted.insert(index.name.split(',').next().unwrap().to_string());
                }
            }
        }
    }
    crate::order::LEAST.set(None);
    // Every index that has a budget ran out of it, or the test would not compare its size.
    let budgeted = [
        "Components",
        "CoreNumbers",
        "Dominators",
        "MaxFlow",
        "SpanningForest",
        "StrongComponents",
        "Triangles",
    ];
    assert_eq!(Vec::from_iter(exhausted), budgeted);
}

/// The same for the indexes that hold what a program, a query, an ontology or shapes say.
#[test]
fn declarative_indexes_do_the_same_work_whatever_discarded_branches_interned() {
    let mut rng = 0x532;
    for round in 0..12 {
        let directed = round % 2 == 0;
        let (mut on, ids) = random_lineages(&mut rng, directed);
        let mut indexes = Vec::new();
        for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
            let program = r#"
                reach(X, Y) :- edge(X, Y).
                reach(X, Z) :- reach(X, Y), edge(Y, Z).
                far(X) :- node(X), !reach("0", X).
                heavy(X, W) :- edge(X, Y, W), W > 1, !far(Y).
            "#;
            let options = DatalogOptions::new().with_policy(policy);
            indexes.push(twins(
                format!("Datalog, {policy}, directed: {directed}"),
                &on,
                |s| Datalog::build_with(s, program, options),
                Datalog::at,
                report!(fact_count),
            ));
            let query = "MATCH (a)-[r]-(b)-[s]-(c)-[t]-(a) RETURN a, b, c";
            let options = StandingOptions::new().with_policy(policy);
            indexes.push(twins(
                format!("StandingQuery, {policy}, directed: {directed}"),
                &on,
                |s| StandingQuery::build_with(s, query, &BTreeMap::new(), options),
                StandingQuery::at,
                report!(columns),
            ));
        }
        for step in 0..12 {
            let edits = 1 + splitmix(&mut rng) % [3, 9, 2 * ids.len() as u64][step % 3];
            on.commit(&mut rng, edits, |rng, g| twin_edit(rng, g, &ids));
            for index in &mut indexes {
                (index.advance)(&on, &format!("round {round}, step {step}"));
            }
        }
    }
    // RDF: random triples over a few predicates.
    let shapes = "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
        [] a sh:NodeShape ; sh:targetSubjectsOf ex:q ; sh:property [ sh:path ex:p ; sh:maxCount 1 ] ;
            sh:property [ sh:path ( ex:q [ sh:zeroOrMorePath ex:p ] ) ; sh:minCount 3 ] .";
    let shapes = crate::shacl::Shapes::parse(shapes, crate::rdf::Format::Turtle, None).unwrap();
    let keys = [
        "http://www.w3.org/2000/01/rdf-schema#subClassOf",
        "http://ex.org/p",
        "http://ex.org/q",
    ];
    for round in 0..8 {
        let iris = scrambled_ids(8 + (splitmix(&mut rng) % 12) as usize);
        let iris: Vec<String> = iris.iter().map(|i| format!("http://ex.org/{i}")).collect();
        let toggle = |rng: &mut u64, g: &mut Graph| {
            let [i, j, k] =
                [iris.len(), iris.len(), keys.len()].map(|n| (splitmix(rng) % n as u64) as usize);
            let (u, v) = (&iris[i], &iris[j]);
            for id in [u, v] {
                if !g.has_node(id) {
                    g.add_node(id).unwrap();
                }
            }
            if !g.has_edge(u, v) || g.remove_parallel_edge(u, v, keys[k]).is_err() {
                let none = Vec::<(&str, Value)>::new();
                g.add_parallel_edge(u, v, Some(keys[k]), 1, none).unwrap();
            }
        };
        let mut on = Lineages::new(|| Graph::new_multi(true));
        on.discard(shuffled(&mut rng, iris.len()).iter().map(|&i| &iris[i]), 5);
        on.commit(&mut rng, 3 * iris.len() as u64, toggle);
        let mut indexes = Vec::new();
        for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
            let options = DatalogOptions::new().with_policy(policy);
            indexes.push(twins(
                format!("Reasoner, {policy}"),
                &on,
                |s| ontology::Reasoner::build_with(s, ontology::Profile::Rdfs, options),
                ontology::Reasoner::at,
                report!(triples),
            ));
            indexes.push(twins(
                format!("Validator, {policy}"),
                &on,
                |s| shacl::Validator::build_with(s, &shapes, policy, None),
                shacl::Validator::at,
                report!(results),
            ));
        }
        for step in 0..12 {
            let edits = 1 + splitmix(&mut rng) % [2, 6, 20][step % 3];
            on.commit(&mut rng, edits, toggle);
            for index in &mut indexes {
                (index.advance)(&on, &format!("round {round}, step {step}"));
            }
        }
    }
}

#[test]
fn strong_components_keep_their_order_and_interval_invariants() {
    let mut rng = 4242;
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        let (mut g, ids) = tie_heavy(true, 30, 45, false, &mut rng);
        for i in 0..30 {
            g.add_node(&format!("isolated{i}")).unwrap();
        }
        let base = g.commit("base");
        let root = StrongComponents::build_with(&base, policy).unwrap();
        root.check_invariants().unwrap();
        let mut history = vec![(base, root)];
        for step in 0..200 {
            let pick = (splitmix(&mut rng) % history.len() as u64) as usize;
            let (parent, prior) = history[pick].clone();
            let mut w = parent.branch();
            for _ in 0..1 + splitmix(&mut rng) % 4 {
                random_edit(&mut rng, &mut w, &ids, "");
            }
            let v = w.commit("");
            let next = prior.at(&v).unwrap();
            let ctx = format!("{policy} step {step}: {:?}", next.stats());
            next.check_invariants()
                .unwrap_or_else(|e| panic!("{ctx}: {e}"));
            let fresh = StrongComponents::build(&v).unwrap();
            assert_eq!(next.components(), fresh.components(), "{ctx}");
            assert_eq!(next.is_acyclic(), fresh.is_acyclic(), "{ctx}");
            history.push((v, next));
        }
    }
}

#[test]
fn strong_component_certificates_and_boundary_lists_survive_random_histories() {
    // Dense random graphs keep large components, so removals exercise the certificate repairs
    // and bypass fallbacks, and insertions merge components through their boundary lists. Half
    // of the steps start from a fresh build of the parent version, whose components all have
    // certificates; the others from the parent's index, with whatever certificates and lists
    // its own history left. Every version is checked against the invariants, a fresh build and
    // the static algorithm.
    let mut rng = 5150;
    let (mut repairs, mut verified, mut merged, mut recomputed) = (0, 0, 0, 0);
    for (n, m) in [(24, 70), (40, 100), (60, 90)] {
        let (mut g, ids) = tie_heavy(true, n, m, false, &mut rng);
        let base = g.commit("base");
        let root = StrongComponents::build_with(&base, UpdatePolicy::Dynamic).unwrap();
        root.check_invariants().unwrap();
        let mut history = vec![(base, root)];
        for step in 0..300 {
            let pick = (splitmix(&mut rng) % history.len() as u64) as usize;
            let (parent, mut prior) = history[pick].clone();
            if splitmix(&mut rng).is_multiple_of(2) {
                prior = StrongComponents::build_with(&parent, UpdatePolicy::Dynamic).unwrap();
            }
            let edges = parent.edges();
            let mut w = parent.branch();
            for _ in 0..1 + splitmix(&mut rng) % 5 {
                let pick = splitmix(&mut rng) as usize;
                match pick % 4 {
                    0 | 1 if !edges.is_empty() => {
                        let (u, v, _) = &edges[(pick / 4) % edges.len()];
                        if w.has_edge(u, v) {
                            w.remove_edge(u, v).unwrap();
                        }
                    }
                    _ => random_edit(&mut rng, &mut w, &ids, ""),
                }
            }
            let v = w.commit("");
            let next = prior.at(&v).unwrap();
            let s = next.stats();
            let ctx = format!("n={n} step {step}: {s:?}");
            next.check_invariants()
                .unwrap_or_else(|e| panic!("{ctx}: {e}"));
            let fresh = StrongComponents::build(&v).unwrap();
            assert_eq!(next.components(), fresh.components(), "{ctx}");
            assert_eq!(next.components(), strongly_connected_components(&v));
            assert_eq!(next.is_acyclic(), fresh.is_acyclic(), "{ctx}");
            if s.mode == UpdateMode::Incremental {
                repairs += s.tree_repairs;
                verified += s.verified_removals;
                merged += s.merged_components;
                recomputed += s.recomputed_components;
            }
            history.push((v, next));
        }
    }
    assert!(
        repairs > 40 && verified > 200 && merged > 100 && recomputed > 40,
        "{repairs} repairs, {verified} verified removals, {merged} merges, {recomputed} \
         recomputations"
    );
}

/// A ring `r0000 -> r0001 -> ... -> r2999 -> r0000` with chords `i -> i + 2`, one strongly
/// connected component.
fn ring_with_chords() -> (Graph, Vec<String>) {
    let ids: Vec<String> = (0..3_000).map(|i| format!("r{i:04}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(&ids).unwrap();
    for i in 0..ids.len() {
        for hop in [1, 2] {
            g.add_edge(&ids[i], &ids[(i + hop) % ids.len()], 1).unwrap();
        }
    }
    (g, ids)
}

#[test]
fn removed_ring_arcs_are_repaired_in_the_certificate_trees() {
    // The out-tree is the depth-first path along the ring and the in-tree follows it towards the
    // arcs that close the ring. Removing ring arcs makes the bypass search go around the whole
    // ring (over its budget, so the index used to rebuild); the certificate instead takes the
    // chord into the head (out-tree) and the chord out of the tail (in-tree), one entry each.
    let (mut g, ids) = ring_with_chords();
    let base = g.commit("ring");
    let index = StrongComponents::build_with(&base, UpdatePolicy::Dynamic).unwrap();
    assert!(index.certified(&ids[0]));
    for i in [1_000, 1_700, 2_400] {
        g.remove_edge(&ids[i], &ids[i + 1]).unwrap();
    }
    let cut = g.commit("three ring arcs removed");
    let moved = index.at(&cut).unwrap();
    let s = moved.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    assert_eq!((s.verified_removals, s.tree_repairs), (3, 6), "{s:?}");
    assert_eq!(s.scanned_edges, 6, "{s:?}");
    assert!(moved.certified(&ids[0]));
    moved.check_invariants().unwrap();
    assert_eq!(moved.component_count(), 1);
    assert_eq!(moved.components(), strongly_connected_components(&cut));
    // A repaired certificate keeps working: cut the chords that replaced the removed arcs.
    for i in [1_000, 1_700] {
        g.remove_edge(&ids[i - 1], &ids[i + 1]).unwrap();
    }
    let again = moved.at(&g.commit("chords removed")).unwrap();
    let s = again.stats();
    assert_eq!(s.mode, UpdateMode::Rebuild, "{s:?}");
    assert!(
        s.reason.as_deref().unwrap().contains("more than half"),
        "{s:?}"
    );
    // The previous index is untouched.
    assert_eq!(moved.component_count(), 1);
    moved.check_invariants().unwrap();
}

#[test]
fn tree_arcs_without_a_lower_neighbor_fall_back_to_a_bypass_search() {
    // a -> b -> c -> a with a detour b -> d -> c and a two-cycle a <-> e, next to five isolated
    // nodes. The search enters c through b before d, so d -> c is no out-tree candidate for c
    // (d has a higher level).
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d", "e", "z1", "z2", "z3", "z4", "z5"])
        .unwrap();
    g.add_edges([
        ("a", "b", 1),
        ("b", "c", 1),
        ("c", "a", 1),
        ("b", "d", 1),
        ("d", "c", 1),
        ("a", "e", 1),
        ("e", "a", 1),
    ])
    .unwrap();
    let base = g.commit("one component");
    let index = StrongComponents::build_with(&base, UpdatePolicy::Dynamic).unwrap();
    g.remove_edge("b", "c").unwrap();
    let detour = g.commit("detour only");
    let moved = index.at(&detour).unwrap();
    let s = moved.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    assert_eq!((s.verified_removals, s.tree_repairs), (1, 0), "{s:?}");
    assert!(s.scanned_edges > 1, "the bypass search ran: {s:?}");
    assert_eq!(moved.component_size("a").unwrap(), 5);
    assert!(
        !moved.certified("a"),
        "a bypassed tree arc voids the certificate"
    );
    moved.check_invariants().unwrap();
    // Without a certificate the next removal searches too; the split recomputes the component
    // and certifies the multi-node piece again.
    g.remove_edge("c", "a").unwrap();
    let split = g.commit("c is a sink");
    let next = moved.at(&split).unwrap();
    let s = next.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    assert_eq!((s.recomputed_components, s.tree_repairs), (1, 0), "{s:?}");
    assert_eq!(next.components(), strongly_connected_components(&split));
    assert_eq!(next.component_size("a").unwrap(), 2);
    assert!(next.certified("e"));
    next.check_invariants().unwrap();
}

#[test]
fn boundary_lists_carry_searches_across_large_components() {
    // Six rings of 500 nodes with chords and no arcs between them. Closing a cycle through
    // three rings used to walk every ring node by node (over the update's budget, so the index
    // rebuilt); with boundary lists each ring is crossed through the members that have arcs to
    // or from other rings.
    let mut g = Graph::directed();
    let rings: Vec<Vec<String>> = (0..6)
        .map(|r| (0..500).map(|i| format!("g{r}n{i:03}")).collect())
        .collect();
    for ring in &rings {
        g.add_nodes(ring).unwrap();
        for i in 0..ring.len() {
            g.add_edge(&ring[i], &ring[(i + 1) % ring.len()], 1)
                .unwrap();
            g.add_edge(&ring[i], &ring[(i + 7) % ring.len()], 1)
                .unwrap();
        }
    }
    let base = g.commit("six rings");
    let index = StrongComponents::build_with(&base, UpdatePolicy::Dynamic).unwrap();
    index.check_invariants().unwrap();
    g.add_edges([
        (rings[0][10].as_str(), rings[1][20].as_str(), 1),
        (rings[1][30].as_str(), rings[2][40].as_str(), 1),
        (rings[2][50].as_str(), rings[0][60].as_str(), 1),
        (rings[3][70].as_str(), rings[4][80].as_str(), 1),
    ])
    .unwrap();
    let target = g.commit("three rings in a cycle");
    let moved = index.at(&target).unwrap();
    let s = moved.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    assert_eq!(s.merged_components, 2, "{s:?}");
    assert!(s.scanned_edges < 50, "{s:?}");
    assert_eq!(moved.component_size(&rings[2][0]).unwrap(), 1_500);
    assert_eq!(moved.components(), strongly_connected_components(&target));
    moved.check_invariants().unwrap();
    assert!(moved.reaches(&rings[3][0], &rings[4][0]).unwrap());
    assert!(!moved.reaches(&rings[4][0], &rings[0][0]).unwrap());
}

#[test]
fn components_with_several_nodes_move_as_sources_and_sinks() {
    // The build orders B < q < A < d < C < e: A = {a1, a2, a3} is entered from q, nothing
    // leaves B = {b1, b2, b3}, and nothing enters C = {c1, c2, c3}.
    let mut g = Graph::directed();
    g.add_nodes([
        "e", "c1", "c2", "c3", "d", "q", "a1", "a2", "a3", "b1", "b2", "b3",
    ])
    .unwrap();
    for ring in [["a1", "a2", "a3"], ["b1", "b2", "b3"], ["c1", "c2", "c3"]] {
        g.add_edges([
            (ring[0], ring[1], 1),
            (ring[1], ring[2], 1),
            (ring[2], ring[0], 1),
        ])
        .unwrap();
    }
    g.add_edges([("q", "a1", 1), ("d", "e", 1)]).unwrap();
    let base = g.commit("three rings");
    let index = StrongComponents::build_with(&base, UpdatePolicy::Dynamic).unwrap();
    g.add_edges([("a2", "b2", 1), ("c3", "d", 1)]).unwrap();
    let target = g.commit("a sink and a source");
    let moved = index.at(&target).unwrap();
    let s = moved.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    assert_eq!(
        (
            s.searched_insertions,
            s.relabelled_components,
            s.merged_components
        ),
        (2, 3, 0),
        "{s:?}"
    );
    assert_eq!(moved.components(), strongly_connected_components(&target));
    moved.check_invariants().unwrap();
    assert!(moved.reaches("q", "b3").unwrap());
    assert!(moved.reaches("c1", "e").unwrap());
    assert!(!moved.reaches("b1", "a1").unwrap());
    assert!(!moved.reaches("d", "c2").unwrap());
}

#[test]
fn core_numbers_keep_a_valid_k_order_across_updates() {
    let mut rng = 7171;
    let mut totals = (0, 0, 0, 0);
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        for (n, m) in [(12, 30), (40, 170), (60, 140)] {
            let (mut g, ids) = tie_heavy(false, n, m, false, &mut rng);
            let base = g.commit("base");
            let root = CoreNumbers::build_with(&base, policy).unwrap();
            root.check_invariants().unwrap();
            let mut history = vec![(base, root)];
            for step in 0..150 {
                let pick = (splitmix(&mut rng) % history.len() as u64) as usize;
                let (parent, prior) = history[pick].clone();
                let mut w = parent.branch();
                for _ in 0..1 + splitmix(&mut rng) % 6 {
                    random_edit(&mut rng, &mut w, &ids, "");
                }
                let v = w.commit("");
                let next = prior.at(&v).unwrap();
                let s = next.stats();
                let ctx = format!("{policy} n={n} step {step}: {s:?}");
                next.check_invariants()
                    .unwrap_or_else(|e| panic!("{ctx}: {e}"));
                let fresh = CoreNumbers::build(&v).unwrap();
                assert_eq!(next.core_numbers(), fresh.core_numbers(), "{ctx}");
                assert_eq!(next.degeneracy(), fresh.degeneracy(), "{ctx}");
                if s.mode == UpdateMode::Incremental {
                    totals.0 += 1;
                    totals.1 += s.candidates;
                    totals.2 += s.promoted;
                    totals.3 += s.demoted;
                }
                history.push((v, next));
            }
        }
    }
    // The histories exercise both directions of the order-based maintenance.
    let (incremental, candidates, promoted, demoted) = totals;
    assert!(
        incremental > 300 && candidates > 100 && promoted > 50 && demoted > 50,
        "{totals:?}"
    );
}

#[test]
fn a_move_inside_a_level_copies_it_only_if_its_ends_change() {
    // Both edges leave every node at core 1. a - c takes a, the first node of the level, from its
    // place; b - c moves nothing.
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("c", "d", 1)]).unwrap();
    let base = g.commit("two edges");
    let index = CoreNumbers::build(&base).unwrap();
    for (x, shared, copied) in [("a", false, 4), ("b", true, 2)] {
        let mut w = base.branch();
        w.add_edge(x, "c", 1).unwrap();
        let target = w.commit("joined");
        let moved = index.at(&target).unwrap();
        let s = moved.stats();
        assert_eq!((s.mode, s.promoted), (UpdateMode::Incremental, 0), "{s:?}");
        assert_eq!(s.copied_blocks, copied, "{x}");
        assert_eq!(moved.shares_levels_with(&index), shared, "{x}");
        moved.check_invariants().unwrap();
        let fresh = CoreNumbers::build(&target).unwrap();
        assert_eq!(moved.core_numbers(), fresh.core_numbers());
        assert_eq!(moved.core_numbers(), index.core_numbers());
    }
}

#[test]
fn core_levels_stay_shared_until_a_level_changes() {
    // A (k + 1)-clique and k outsiders, outsider i joined to the first i clique nodes: its core
    // number is exactly i, so the index holds k + 1 levels (four leaves of the level table).
    let k = 100;
    let clique: Vec<String> = (0..=k).map(|i| format!("h{i:03}")).collect();
    let outsiders: Vec<String> = (0..k).map(|i| format!("o{i:03}")).collect();
    let mut g = Graph::undirected();
    g.add_nodes(clique.iter().chain(&outsiders)).unwrap();
    for (i, a) in clique.iter().enumerate() {
        for b in &clique[i + 1..] {
            g.add_edge(a, b, 1).unwrap();
        }
    }
    for (i, o) in outsiders.iter().enumerate() {
        for h in &clique[..i] {
            g.add_edge(o, h, 1).unwrap();
        }
    }
    let base = g.commit("clique and outsiders");
    let index = CoreNumbers::build(&base).unwrap();
    assert_eq!(index.degeneracy(), k as u32);
    assert_eq!(index.k_core_size(6), 101 + 94);
    // An empty commit, a reweight and a policy switch change no level: the table is not copied.
    let mut w = base.branch();
    let empty = index.at(&w.commit("empty")).unwrap();
    w.set_weight(&clique[0], &clique[1], 2).unwrap();
    let reweighted = index.at(&w.commit("reweight")).unwrap();
    let dynamic = index.with_policy(UpdatePolicy::Dynamic);
    for same in [&empty, &reweighted, &dynamic] {
        assert!(same.shares_levels_with(&index), "{:?}", same.stats());
        assert_eq!(same.stats().copied_blocks, 0, "{:?}", same.stats());
    }
    assert_eq!(reweighted.mode(), UpdateMode::Incremental);
    // A sibling that raises outsider 5 to core 6 copies the one leaf holding levels 5 and 6.
    let mut s = base.branch();
    s.add_edge(&outsiders[5], &clique[5], 1).unwrap();
    let raised = index.at(&s.commit("raise outsider 5")).unwrap();
    assert_eq!(raised.mode(), UpdateMode::Incremental);
    assert!(!raised.shares_levels_with(&index));
    assert_eq!(raised.level_sharing(&index), (4, 3));
    assert_eq!(raised.core_number(&outsiders[5]).unwrap(), 6);
    assert_eq!(raised.k_core_size(6), 101 + 95);
    raised.check_invariants().unwrap();
    // The parent is intact.
    index.check_invariants().unwrap();
    assert_eq!(index.core_number(&outsiders[5]).unwrap(), 5);
    assert_eq!(index.k_core_size(6), 101 + 94);
    assert_eq!(
        raised.core_numbers(),
        CoreNumbers::build(raised.snapshot())
            .unwrap()
            .core_numbers()
    );
}

#[test]
fn max_flows_stay_feasible_conserved_and_maximal_across_updates() {
    let mut rng = 9090;
    let mut reused = 0;
    for directed in [true, false] {
        for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
            let (mut g, ids) = tie_heavy(directed, 24, 70, false, &mut rng);
            for (i, id) in ids.iter().enumerate().take(6) {
                let target = &ids[(i * 5 + 7) % ids.len()];
                if !g.has_edge(id, target) && id != target {
                    g.add_edge(id, target, 3).unwrap();
                }
            }
            let (s, t) = (ids[0].clone(), ids[1].clone());
            let base = g.commit("base");
            let root = MaxFlow::build_with(&base, &s, &t, policy).unwrap();
            root.check_flow().unwrap();
            let mut history = vec![(base, root)];
            for step in 0..150 {
                let pick = (splitmix(&mut rng) % history.len() as u64) as usize;
                let (parent, prior) = history[pick].clone();
                let mut w = parent.branch();
                for _ in 0..1 + splitmix(&mut rng) % 4 {
                    random_edit(&mut rng, &mut w, &ids, &s);
                }
                if !w.has_node(&t) {
                    w.add_node(&t).unwrap();
                }
                let v = w.commit("");
                let next = prior.at(&v).unwrap();
                let ctx = format!("{directed} {policy} step {step}: {:?}", next.stats());
                next.check_flow().unwrap_or_else(|e| panic!("{ctx}: {e}"));
                let fresh = MaxFlow::build(&v, &s, &t).unwrap();
                assert_eq!(next.value(), fresh.value(), "{ctx}");
                assert_eq!(next.source_side(), fresh.source_side(), "{ctx}");
                reused += u32::from(next.stats().reused_cut);
                history.push((v, next));
            }
        }
    }
    assert!(reused > 20, "the cut-reuse path ran {reused} times");
}

#[test]
fn a_reused_cut_grows_by_path_copying() {
    // s reaches 2,000 nodes and the sink none: the source side holds them all. Every sibling
    // gains one more reachable node; its cut shares every block with the parent's but the paths
    // to that node, and the siblings and the parent stay independent.
    let mut g = Graph::directed();
    let ids: Vec<String> = (0..2_000).map(|i| format!("n{i:04}")).collect();
    let extra: Vec<String> = (0..20).map(|i| format!("x{i:02}")).collect();
    g.add_nodes(["s", "t"]).unwrap();
    g.add_nodes(&ids).unwrap();
    g.add_nodes(&extra).unwrap();
    for id in &ids {
        g.add_edge("s", id, 1).unwrap();
    }
    let base = g.commit("wide source side");
    let index = MaxFlow::build(&base, "s", "t").unwrap();
    assert_eq!(index.source_side().len(), 2_001);
    let mut siblings = Vec::new();
    for x in &extra {
        let mut w = base.branch();
        w.add_edge("s", x, 1).unwrap();
        let v = w.commit("one more");
        let grown = index.at(&v).unwrap();
        let stats = grown.stats();
        assert!(
            stats.reused_cut && stats.mode == UpdateMode::Incremental,
            "{stats:?}"
        );
        assert!((1..=4).contains(&stats.copied_blocks), "{stats:?}");
        let (leaves, shared) = grown.side_sharing(&index);
        assert!(
            leaves > 60 && shared + 1 >= leaves,
            "{leaves} leaves, {shared} shared"
        );
        assert_eq!(
            grown.source_side(),
            MaxFlow::build(&v, "s", "t").unwrap().source_side()
        );
        siblings.push((x.clone(), grown));
    }
    assert_eq!(index.source_side().len(), 2_001);
    for (x, grown) in &siblings {
        assert_eq!(grown.source_side().len(), 2_002);
        for (y, _) in &siblings {
            assert_eq!(grown.on_source_side(y).unwrap(), x == y);
        }
    }
}

/// Compares an index of `base` with the ones moved to its children, both ways, and those with each
/// other: the number of changes listed, and the most work that one difference took.
fn index_differences<I, C>(
    base: Result<I>,
    children: &[Snapshot],
    at: impl Fn(&I, &Snapshot) -> Result<I>,
    diff: impl Fn(&I, &I) -> Result<Vec<C>>,
) -> (usize, usize) {
    use crate::graph::work::{DIFF_WORK, take};
    let mut all = vec![base.unwrap()];
    for child in children {
        all.push(at(&all[0], child).unwrap());
    }
    let (mut changes, mut work) = (0, 0);
    for (i, a) in all.iter().enumerate() {
        for (j, b) in all.iter().enumerate() {
            take(&DIFF_WORK);
            changes += diff(a, b).unwrap().len();
            let read = take(&DIFF_WORK);
            assert!(
                i != j || read == 0,
                "an index shares everything with itself"
            );
            work = work.max(read);
        }
    }
    (changes, work)
}

#[test]
fn differences_after_one_edge_read_little_of_indexes_of_a_large_graph() {
    let n = 10_000;
    let ids: Vec<String> = (0..n).map(|i| format!("n{i:05}")).collect();
    let id = |i: usize| ids[i].as_str();
    let policy = UpdatePolicy::Dynamic;
    // A tree with four children per node; behind its last leaf p and q, which end a flow.
    let mut g = Graph::undirected();
    g.add_nodes(&ids).unwrap();
    g.add_nodes(["p", "q", "single"]).unwrap();
    g.add_edges((1..n).map(|i| (id((i - 1) / 4), id(i), 5)))
        .unwrap();
    g.add_edges([(id(n - 1), "p", 2), ("p", "q", 3)]).unwrap();
    let base = g.commit("tree");
    let child = |edit: &dyn Fn(&mut Graph) -> Result<()>| {
        let mut w = base.branch();
        edit(&mut w).unwrap();
        w.commit("one edge")
    };
    let children = [
        child(&|w| w.add_edge(id(9_001), id(9_002), 1)), // two leaves of one parent
        child(&|w| w.add_edge(id((7_000 - 5) / 16), id(7_000), 1)), // a leaf and its grandparent
        child(&|w| w.add_edge(id(123), "single", 1)),
        child(&|w| w.set_weight(id(n - 1), "p", 4)),
    ];
    let options = SsspOptions::new().with_policy(policy);
    let weak = ConnectivityOptions::new().with_policy(policy);
    let paths = ShortestPaths::build_with(&base, id(0), options);
    let paths = index_differences(paths, &children, ShortestPaths::at, ShortestPaths::diff);
    let tree = Dominators::build_with(&base, id(0), policy);
    let tree = index_differences(tree, &children, Dominators::at, Dominators::diff);
    let flow = MaxFlow::build_with(&base, id(0), "q", policy);
    let flow = index_differences(flow, &children, MaxFlow::at, MaxFlow::diff);
    let components = Components::build_with(&base, weak);
    let components = index_differences(components, &children, Components::at, Components::diff);
    let forest = SpanningForest::build_with(&base, policy);
    let forest = index_differences(forest, &children, SpanningForest::at, SpanningForest::diff);
    let triangles = Triangles::build_with(&base, policy);
    let triangles = index_differences(triangles, &children, Triangles::at, Triangles::diff);
    let cores = CoreNumbers::build_with(&base, policy);
    let cores = index_differences(cores, &children, CoreNumbers::at, CoreNumbers::diff);
    // Rings of 100 nodes, two of them with an arc to a third: an arc back merges two rings.
    let mut g = Graph::directed();
    g.add_nodes(&ids).unwrap();
    g.add_edges((0..n).map(|i| (id(i), id(i / 100 * 100 + (i + 1) % 100), 1)))
        .unwrap();
    g.add_edges([(id(300), id(7_000), 1), (id(500), id(7_000), 1)])
        .unwrap();
    let base = g.commit("rings");
    let children = [300, 500].map(|v| {
        let mut w = base.branch();
        w.add_edge(id(7_000), id(v), 1).unwrap();
        w.commit("one arc")
    });
    let rings = StrongComponents::build_with(&base, policy);
    let rings = index_differences(
        rings,
        &children,
        StrongComponents::at,
        StrongComponents::diff,
    );
    for (what, (changes, work)) in [
        ("paths", paths),
        ("dominators", tree),
        ("flow", flow),
        ("components", components),
        ("forest", forest),
        ("triangles", triangles),
        ("cores", cores),
        ("strong", rings),
    ] {
        let read = format!("{what}: {changes} changes, {work} slots and entries read");
        assert!(changes > 0 && (1..=1_000).contains(&work), "{read}");
    }
}

#[test]
fn changes_of_a_validation_read_little_of_many_results() {
    use crate::graph::work::{DIFF_WORK, take};
    use crate::shacl::{Shapes, Validator};
    let shapes = "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix : <http://ex/> .
        :S sh:targetClass :P ; sh:property [ sh:path :name ; sh:minCount 1 ] .";
    let shapes = Shapes::parse(shapes, rdf::Format::Turtle, None).unwrap();
    let mut g = Graph::new_multi(true);
    g.add_nodes(["http://ex/P", "\"name\""]).unwrap();
    let ids: Vec<String> = (0..5_000).map(|i| format!("http://ex/n{i}")).collect();
    g.add_nodes(&ids).unwrap();
    let none = std::iter::empty::<(&str, Value)>;
    for id in &ids {
        g.add_parallel_edge(id, "http://ex/P", Some(rdf::RDF_TYPE), 1, none())
            .unwrap();
    }
    let base = Validator::build(&g.commit("no names"), &shapes).unwrap();
    let children = [7, 4_321].map(|i: usize| {
        let mut w = base.snapshot().branch();
        w.add_parallel_edge(&ids[i], "\"name\"", Some("http://ex/name"), 1, none())
            .unwrap();
        base.at(&w.commit("one name")).unwrap()
    });
    let versions = [&base, &children[0], &children[1]];
    for (i, a) in versions.into_iter().enumerate() {
        for (j, b) in versions.into_iter().enumerate() {
            take(&DIFF_WORK);
            let feed = a.changes(b).unwrap();
            let read = take(&DIFF_WORK);
            let named = |k: usize| usize::from(k > 0 && i != j);
            assert_eq!((feed.added.len(), feed.removed.len()), (named(i), named(j)));
            assert!(read <= 300, "read {read} of 5,000 results");
        }
    }
}

#[test]
fn depth_first_searches_open_each_neighbor_list_once() {
    use crate::graph::work::{BLOCKS_COMPARED, BUCKET_VIEWS, take};
    // From the first degree at which lists are chunked.
    for n in [65usize, 130, 260] {
        let ids: Vec<String> = (0..n).map(|i| format!("{i:03}")).collect();
        for directed in [true, false] {
            let mut g = Graph::new(directed);
            g.add_nodes(&ids).unwrap();
            let pairs = (0..n).flat_map(|i| (if directed { 0 } else { i }..n).map(move |j| (i, j)));
            g.add_edges(pairs.map(|(i, j)| (&ids[i], &ids[j], 1)))
                .unwrap();
            let s = g.commit("complete");
            assert_eq!(s.out_degree(&ids[0]), Ok(n));
            take(&BLOCKS_COMPARED);
            assert!(s.state().out(0).get(64).is_some());
            assert!(take(&BLOCKS_COMPARED) > 0, "a position is searched for");
            let check = |name: &str, run: &dyn Fn()| {
                take(&BUCKET_VIEWS);
                run();
                let work = (take(&BLOCKS_COMPARED), take(&BUCKET_VIEWS));
                assert!(
                    work.0 == 0 && work.1 <= 4 * n,
                    "{name}, {n} nodes, directed: {directed}: (blocks compared, lists opened) = {work:?}"
                );
            };
            check("dfs", &|| assert_eq!(dfs(&s, &ids[0]).unwrap().len(), n));
            check("strongly_connected_components", &|| {
                assert_eq!(strongly_connected_components(&s).len(), 1);
            });
            check("dominator_tree", &|| {
                assert_eq!(dominator_tree(&s, &ids[0]).unwrap().len(), n - 1);
            });
            check("Dominators", &|| {
                assert_eq!(Dominators::build(&s, &ids[0]).unwrap().tree().len(), n - 1);
            });
            if directed {
                check("StrongComponents", &|| {
                    let index = StrongComponents::build(&s).unwrap();
                    assert_eq!(index.component_count(), 1);
                });
            } else {
                check("bridges", &|| assert!(bridges(&s).unwrap().is_empty()));
                check("articulation_points", &|| {
                    assert!(articulation_points(&s).unwrap().is_empty());
                });
            }
        }
    }
}

#[test]
fn extracting_a_cycle_examines_each_arc_at_most_once() {
    use crate::graph::work::{CYCLE_PROBES, take};
    // Each node of a cycle has all the `k` nodes before the cycle as its first predecessors.
    for k in [2usize, 20, 80] {
        let before: Vec<String> = (0..k).map(|i| format!("a{i:02}")).collect();
        let cycle: Vec<String> = (0..k).map(|i| format!("x{i:02}")).collect();
        let mut g = Graph::directed();
        g.add_nodes(before.iter().chain(&cycle)).unwrap();
        g.add_edges(
            before
                .iter()
                .flat_map(|u| cycle.iter().map(move |v| (u, v, 1))),
        )
        .unwrap();
        g.add_edges((0..k).map(|i| (&cycle[i], &cycle[(i + 1) % k], 1)))
            .unwrap();
        let s = g.commit("a cycle behind a complete bipartite graph");
        take(&CYCLE_PROBES);
        let Err(Error::NotAcyclic { cycle: found }) = topological_sort(&s) else {
            panic!("the graph has a cycle");
        };
        assert_eq!(found.len(), k + 1);
        // All arcs, and so not `O(n)`: see "Topological order" in `docs/algorithms.md`.
        assert_eq!(take(&CYCLE_PROBES), k * (k + 1));
        assert_eq!(s.edge_count(), k * (k + 1));
    }
}

#[test]
fn attributed_content_diff_has_logarithmic_bucket_cost_per_edge() {
    use crate::graph::work::{ATTRIBUTE_MAPS_COMPARED as COMPARED, take};
    for n in [9usize, 33, 65] {
        let mut g = Graph::directed();
        let ids: Vec<_> = (0..n).map(|i| i.to_string()).collect();
        g.add_nodes(ids.iter().map(String::as_str)).unwrap();
        for u in &ids {
            for v in &ids {
                g.add_edge(u, v, 1).unwrap();
                g.set_edge_attr(u, v, "a", 0).unwrap();
            }
        }
        let s = g.commit("");
        let t = Snapshot::from_bytes(&s.to_bytes()).unwrap();
        take(&COMPARED);
        assert!(diff_by_content(&s, &t).unwrap().is_empty());
        let per_edge = n.ilog2() as usize + 2;
        assert!(take(&COMPARED) <= 2 * n * n * per_edge);
    }
}

#[test]
fn a_path_across_a_history_cut_visits_every_commit_after_the_cut() {
    use crate::graph::work::{PATH_ENTRIES, take};
    let mut g = Graph::directed();
    g.add_node("s").unwrap();
    let mut base = g.commit("node");
    for _ in 0..64 {
        base = g.commit("before the cut");
    }
    let mut w = base.without_history().branch();
    let mut target = base.clone();
    for _ in 0..64 {
        target = w.commit("after the cut");
    }
    assert_eq!((base.depth(), target.depth()), (64, 64));
    let index = ShortestPaths::build(&base, "s").unwrap();
    take(&PATH_ENTRIES);
    let moved = index.at(&target).unwrap();
    assert_eq!(take(&PATH_ENTRIES), 64);
    let s = moved.stats();
    assert_eq!((s.version_steps, s.changed_edges), (64, 0));
    assert_eq!(moved.distances(), index.distances());
}

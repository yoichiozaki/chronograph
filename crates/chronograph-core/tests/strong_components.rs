//! Strongly connected components maintained across versions, checked against mutual
//! reachability computed by plain traversal of a map model (no production algorithm involved).

mod common;

use chronograph_core::{
    Error, Graph, Snapshot, StrongComponents, UpdateMode, UpdatePolicy, strong_components,
    strongly_connected_components,
};
use common::{Model, Rng};

fn ids(index: &StrongComponents) -> Vec<Vec<String>> {
    index
        .components()
        .iter()
        .map(|c| c.iter().map(|s| s.to_string()).collect())
        .collect()
}

/// Every query of `index` against the model, all pairs included.
fn check(model: &Model, index: &StrongComponents, ctx: &str) {
    let expected = model.strong_components();
    assert_eq!(ids(index), expected, "{ctx}: components");
    assert_eq!(index.component_count(), expected.len(), "{ctx}: count");
    assert_eq!(index.is_acyclic(), !model.has_cycle(), "{ctx}: acyclic");
    for component in &expected {
        for n in component {
            assert_eq!(index.component_size(n).unwrap(), component.len(), "{ctx}");
            assert_eq!(*index.representative(n).unwrap(), component[0], "{ctx}");
        }
    }
    let reach: Vec<(String, std::collections::BTreeSet<String>)> = model
        .nodes
        .iter()
        .map(|n| (n.clone(), model.reachable(n)))
        .collect();
    for (u, from_u) in &reach {
        for (v, from_v) in &reach {
            assert_eq!(
                index.reaches(u, v).unwrap(),
                from_u.contains(v),
                "{ctx}: reaches({u}, {v})"
            );
            assert_eq!(
                index.strongly_connected(u, v).unwrap(),
                from_u.contains(v) && from_v.contains(u),
                "{ctx}: strongly_connected({u}, {v})"
            );
        }
    }
}

fn chain(names: &[&str], extra_isolated: usize) -> Graph {
    let mut g = Graph::directed();
    g.add_nodes(names.iter().copied()).unwrap();
    for i in 0..extra_isolated {
        g.add_node(&format!("zz{i:03}")).unwrap();
    }
    for w in names.windows(2) {
        g.add_edge(w[0], w[1], 1).unwrap();
    }
    g
}

#[test]
fn cycle_closing_insertions_merge_components_incrementally() {
    let mut g = chain(&["a", "b", "c", "d"], 0);
    let v1 = strong_components(&g.commit("chain")).unwrap();
    assert_eq!(v1.component_count(), 4);
    assert!(v1.is_acyclic());
    g.add_edge("d", "b", 1).unwrap();
    let v2 = v1.at(&g.commit("loop b-c-d")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    assert_eq!(v2.stats().merged_components, 2);
    assert_eq!(v2.stats().searched_insertions, 1);
    assert_eq!(
        ids(&v2),
        vec![
            vec!["a".to_string()],
            vec!["b".to_string(), "c".to_string(), "d".to_string()]
        ]
    );
    assert!(!v2.is_acyclic());
    g.add_edge("d", "a", 1).unwrap();
    let v3 = v2.at(&g.commit("loop a-...-d")).unwrap();
    assert_eq!(v3.component_count(), 1);
    assert_eq!(v3.stats().merged_components, 1);
    // Older indexes are untouched.
    assert_eq!((v1.component_count(), v2.component_count()), (4, 2));
}

#[test]
fn insertions_that_respect_the_order_need_no_search() {
    let mut g = chain(&["a", "b", "c"], 0);
    let v1 = StrongComponents::build(&g.commit("chain")).unwrap();
    g.add_edge("a", "c", 1).unwrap();
    let v2 = v1.at(&g.commit("shortcut")).unwrap();
    assert_eq!(v2.stats().ordered_insertions, 1);
    assert_eq!(v2.stats().searched_insertions, 0);
    assert_eq!(v2.component_count(), 3);
}

#[test]
fn reordering_keeps_reachability_answers_exact() {
    // Two chains; the new arc d -> a orders c-d before a-b.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 1), ("c", "d", 1)]).unwrap();
    let mut model = Model::new(true);
    for n in ["a", "b", "c", "d"] {
        model.nodes.insert(n.into());
    }
    model.edges.insert(("a".into(), "b".into()), 1);
    model.edges.insert(("c".into(), "d".into()), 1);
    let v1 = StrongComponents::build(&g.commit("")).unwrap();
    check(&model, &v1, "before");
    for (u, v) in [("d", "a"), ("b", "c")] {
        g.add_edge(u, v, 1).unwrap();
        model.edges.insert((u.into(), v.into()), 1);
        let next = v1.at(&g.commit(&format!("{u}->{v}"))).unwrap();
        check(&model, &next, &format!("after {u}->{v}"));
    }
}

#[test]
fn conservative_policy_rebuilds_on_removals_with_a_reason() {
    let mut g = chain(&["a", "b", "c"], 0);
    g.add_edge("c", "a", 1).unwrap();
    let v1 = StrongComponents::build(&g.commit("cycle")).unwrap();
    g.remove_edge("b", "c").unwrap();
    let v2 = v1.at(&g.commit("cut")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Rebuild);
    let reason = v2.stats().reason.clone().unwrap();
    assert!(reason.contains("removed"), "{reason}");
    assert_eq!(v2.component_count(), 3);
}

#[test]
fn dynamic_removals_bypassed_inside_a_component_stay_incremental() {
    let mut g = chain(&["a", "b", "c"], 4);
    g.add_edges([("c", "a", 1), ("a", "c", 1)]).unwrap();
    let v1 = StrongComponents::build_with(&g.commit("cycle"), UpdatePolicy::Dynamic).unwrap();
    g.remove_edge("a", "c").unwrap();
    let v2 = v1.at(&g.commit("drop chord")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    assert_eq!(v2.stats().verified_removals, 1);
    assert_eq!(v2.stats().recomputed_components, 0);
    assert_eq!(v2.component_size("b").unwrap(), 3);
}

#[test]
fn dynamic_removals_that_split_a_component_recompute_it_locally() {
    let mut g = chain(&["a", "b", "c"], 4);
    g.add_edge("c", "a", 1).unwrap();
    let v1 = StrongComponents::build_with(&g.commit("cycle"), UpdatePolicy::Dynamic).unwrap();
    g.remove_edge("b", "c").unwrap();
    let v2 = v1.at(&g.commit("cut")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental, "{:?}", v2.stats());
    assert_eq!(v2.stats().recomputed_components, 1);
    assert_eq!(v2.component_count(), 7);
    assert!(v2.is_acyclic());
    assert!(v2.reaches("c", "b").unwrap() && !v2.reaches("b", "c").unwrap());
    // Removing a node of a multi-node component recomputes it as well.
    let mut h = v1.snapshot().branch();
    h.remove_node("b").unwrap();
    let v3 = v1.at(&h.commit("without b")).unwrap();
    assert_eq!(v3.mode(), UpdateMode::Incremental);
    assert_eq!(v3.stats().removed_nodes, 1);
    assert_eq!(v3.component_count(), 6);
    assert!(v3.reaches("c", "a").unwrap() && !v3.reaches("a", "c").unwrap());
}

#[test]
fn splitting_a_component_with_most_of_the_nodes_rebuilds() {
    let mut g = chain(&["a", "b", "c", "d"], 1);
    g.add_edge("d", "a", 1).unwrap();
    let v1 = StrongComponents::build_with(&g.commit("cycle"), UpdatePolicy::Dynamic).unwrap();
    g.remove_edge("a", "b").unwrap();
    let v2 = v1.at(&g.commit("cut")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Rebuild);
    let reason = v2.stats().reason.clone().unwrap();
    assert!(reason.contains("more than half"), "{reason}");
    assert_eq!(v2.component_count(), 5);
}

#[test]
fn searches_count_only_the_entries_they_examine() {
    // {u -> v, u -> a, u -> b, a -> v, b -> v} plus v -> u, which closes the cycles. Built in
    // one step, the component has a certificate and u -> v is in neither of its trees (the
    // build reaches v through a), so removing it examines nothing.
    let mut g = Graph::directed();
    g.add_nodes(["u", "v", "a", "b"]).unwrap();
    g.add_edges([
        ("u", "v", 1),
        ("u", "a", 1),
        ("u", "b", 1),
        ("a", "v", 1),
        ("b", "v", 1),
    ])
    .unwrap();
    let dag = g.commit("dag");
    g.add_edge("v", "u", 1).unwrap();
    let one = g.commit("one");
    g.remove_edge("u", "v").unwrap();
    let bypassed = g.commit("bypassed");
    let built = StrongComponents::build_with(&one, UpdatePolicy::Dynamic).unwrap();
    let s = built.at(&bypassed).unwrap().stats().clone();
    assert_eq!(
        (s.mode, s.verified_removals, s.scanned_edges),
        (UpdateMode::Incremental, 1, 0),
        "{s:?}"
    );
    // Merged by the insertion of v -> u, the same component has no certificate: the removal
    // runs the bypass search, which reads u's two other successors, then meets them at the
    // first predecessor of v.
    let merged = StrongComponents::build_with(&dag, UpdatePolicy::Dynamic)
        .unwrap()
        .at(&one)
        .unwrap();
    assert_eq!(merged.stats().merged_components, 3);
    let moved = merged.at(&bypassed).unwrap();
    let s = moved.stats();
    assert_eq!((s.mode, s.verified_removals), (UpdateMode::Incremental, 1));
    assert_eq!(s.scanned_edges, 3, "{s:?}");
    // Closing a 3,000-node chain: the arc spans the whole topological order, so it may examine at
    // most max(1024, (n + m) / 64) = 1,024 entries. One entry each shows that neither end is a
    // source or a sink; the search walks the chain until the others are spent, and the list it
    // could not reserve is not counted.
    let names: Vec<String> = (0..3_000).map(|i| format!("c{i:04}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut g = chain(&refs, 0);
    let index = StrongComponents::build(&g.commit("chain")).unwrap();
    g.add_edge(refs[2_999], refs[0], 1).unwrap();
    let ring = g.commit("ring");
    let moved = index.at(&ring).unwrap();
    let fresh = StrongComponents::build(&ring).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert_eq!(
        moved.stats().scanned_edges,
        1_024 + fresh.stats().scanned_edges,
        "{:?}",
        moved.stats()
    );
}

#[test]
fn bypasses_are_searched_from_the_cheaper_end() {
    // A hub with arcs to and from 3,000 leaves, one of which has arcs to and from z as well. When
    // the hub's arc to it goes, the search reads the one arc into the leaf and those into z up to
    // the one from the hub, instead of the hub's 3,000 arcs: they exceed the budget of
    // (3,002 + 6,003) / 4 = 2,251 entries.
    let leaves: Vec<String> = (1..3_000).map(|i| format!("x{i:04}")).collect();
    // The build starts at the smallest ID, so either the leaf has lost its parent in the
    // certificate, or the hub. The first attempt is to find another one: the leaf has one
    // candidate, and of the hub's list a repair reads 64 entries more than the leaf has. The
    // branch that interned the two first, and was dropped, changes nothing.
    for (leaf, repair, search) in [("leaf", 1, 2), ("a leaf", 64 + 1, 3)] {
        for order in [["hub", leaf], [leaf, "hub"]] {
            let root = Graph::directed().commit("root");
            root.branch().add_nodes(order).unwrap();
            let mut g = root.branch();
            g.add_nodes(["hub", leaf, "z"]).unwrap();
            g.add_nodes(&leaves).unwrap();
            let spokes = leaves.iter().map(|x| ("hub", x.as_str()));
            for (u, v) in spokes.chain([("hub", leaf), ("hub", "z"), (leaf, "z")]) {
                g.add_edges([(u, v, 1), (v, u, 1)]).unwrap();
            }
            let star = g.commit("star");
            let index = StrongComponents::build_with(&star, UpdatePolicy::Dynamic).unwrap();
            g.remove_edge("hub", leaf).unwrap();
            let moved = index.at(&g.commit("cut")).unwrap();
            let s = moved.stats();
            assert_eq!(
                (s.mode, s.verified_removals, s.tree_repairs),
                (UpdateMode::Incremental, 1, 0),
                "{order:?}: {s:?}"
            );
            assert_eq!(s.scanned_edges, repair + search, "{order:?}: {s:?}");
            assert_eq!(moved.component_count(), 1);
        }
    }
}

#[test]
fn repairs_at_many_hubs_leave_the_budget_alone() {
    // 30 hubs, each with arcs to and from 500 leaves. The arc from each hub to its first leaf
    // goes; the last leaf leads there, too. A dropped branch interned the hubs first or the leaves.
    // The certificates that it decided about let every hub read its whole list once and spend half
    // of what was left of the budget, so that one order needed a rebuild.
    let hubs: Vec<String> = (0..30).map(|h| format!("hub{h}")).collect();
    let leaves: Vec<String> = (0..500).map(|i| format!("leaf{i:03}")).collect();
    let mut outcomes = Vec::new();
    for hubs_first in [true, false] {
        let root = Graph::directed().commit("root");
        let mut dropped = root.branch();
        if hubs_first {
            dropped.add_nodes(&hubs).unwrap();
        }
        let mut g = root.branch();
        for (h, hub) in hubs.iter().enumerate() {
            let leaves: Vec<String> = leaves.iter().map(|x| format!("h{h}_{x}")).collect();
            dropped.add_nodes(&leaves).unwrap();
            g.add_node(hub).unwrap();
            g.add_nodes(&leaves).unwrap();
            let spokes = leaves.iter().map(String::as_str);
            g.add_edges(spokes.clone().map(|x| (hub.as_str(), x, 1)))
                .unwrap();
            g.add_edges(spokes.map(|x| (x, hub.as_str(), 1))).unwrap();
            g.add_edge(&leaves[499], &leaves[0], 1).unwrap();
        }
        dropped.commit("dropped");
        let index =
            StrongComponents::build_with(&g.commit("stars"), UpdatePolicy::Dynamic).unwrap();
        for (h, hub) in hubs.iter().enumerate() {
            g.remove_edge(hub, &format!("h{h}_leaf000")).unwrap();
        }
        let moved = index.at(&g.commit("cut")).unwrap();
        let mut stats = moved.stats().clone();
        assert_eq!(stats.mode, UpdateMode::Incremental, "{stats:?}");
        assert_eq!(moved.component_count(), 30);
        assert!(stats.scanned_edges <= 30 * (64 + 4), "{stats:?}");
        stats.copied_blocks = 0;
        outcomes.push(stats);
    }
    assert_eq!(outcomes[0], outcomes[1]);
}

#[test]
fn the_half_graph_rule_counts_live_nodes_only() {
    // The only cycle a ⇄ b is split: it holds both nodes, more than half of the graph. IDs
    // interned by a discarded sibling, or left behind by removed nodes, enlarge the handle
    // space but must not change that decision.
    let mut outcomes = Vec::new();
    for holes in ["none", "sibling", "removed"] {
        let mut g = Graph::directed();
        let root = g.commit("root");
        match holes {
            "sibling" => root.branch().add_nodes(["x", "y", "z"]).unwrap(),
            "removed" => {
                g.add_nodes(["x", "y", "z"]).unwrap();
                g.commit("extra");
                for n in ["x", "y", "z"] {
                    g.remove_node(n).unwrap();
                }
            }
            _ => {}
        }
        g.add_nodes(["a", "b"]).unwrap();
        g.add_edges([("a", "b", 1), ("b", "a", 1)]).unwrap();
        let s = g.commit("two-cycle");
        let index = StrongComponents::build_with(&s, UpdatePolicy::Dynamic).unwrap();
        g.remove_edge("a", "b").unwrap();
        let t = g.commit("cut");
        assert_eq!(s.node_count(), 2);
        let moved = index.at(&t).unwrap();
        outcomes.push((
            holes,
            moved.mode(),
            moved.stats().reason.clone(),
            moved.components(),
        ));
    }
    for (holes, mode, reason, components) in &outcomes {
        assert_eq!(*mode, UpdateMode::Rebuild, "{holes}");
        let reason = reason.as_deref().unwrap_or("");
        assert!(reason.contains("holding 2 nodes"), "{holes}: {reason}");
        assert_eq!(components.len(), 2, "{holes}");
    }
}

#[test]
fn cycles_through_most_of_the_graph_rebuild_with_a_reason() {
    // Closing a 3,000-node chain into a cycle makes both ordered searches walk the whole chain.
    // The arc spans the whole topological order, so its searches may examine at most a
    // sixty-fourth of the graph (at least 1,024 entries) and the index rebuilds after that.
    let names: Vec<String> = (0..3_000).map(|i| format!("c{i:04}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut g = chain(&refs, 0);
    let v1 = StrongComponents::build(&g.commit("chain")).unwrap();
    g.add_edge(refs[2_999], refs[0], 1).unwrap();
    let v2 = v1.at(&g.commit("ring")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Rebuild, "{:?}", v2.stats());
    let reason = v2.stats().reason.clone().unwrap();
    assert!(reason.contains("exceeded their budget"), "{reason}");
    assert_eq!(v2.component_count(), 1);
    // A short cycle in the same graph stays incremental.
    let mut w = g.commit("").branch();
    w.remove_edge(refs[2_999], refs[0]).unwrap();
    let v3 = v1.at(&w.commit("chain again")).unwrap();
    let mut w = w.commit("").branch();
    w.add_edge(refs[20], refs[10], 1).unwrap();
    let v4 = v3.at(&w.commit("short cycle")).unwrap();
    assert_eq!(v4.mode(), UpdateMode::Incremental, "{:?}", v4.stats());
    assert_eq!(v4.component_size(refs[15]).unwrap(), 11);
}

#[test]
fn arcs_out_of_sources_and_into_sinks_need_no_search() {
    // A 30,000-node chain c00000 -> ... -> c29999 with a leaf hanging off its head. A new node z
    // with an arc into the chain, and an arc from the chain into the leaf, both run against the
    // topological order across a third of it, where searches would walk 10,000 nodes each. z
    // has no predecessor and the leaf no successor, so no cycle can close through either arc:
    // z moves into the lower half of c20000's label interval and the leaf into the upper half
    // of c10000's. The only entry read is c09999 -> c10000, which shows that c10000 is no source.
    let names: Vec<String> = (0..30_000).map(|i| format!("c{i:05}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut g = chain(&refs, 0);
    g.add_node("leaf").unwrap();
    g.add_edge(refs[0], "leaf", 1).unwrap();
    let base = g.commit("chain and leaf");
    let index = StrongComponents::build_with(&base, UpdatePolicy::Dynamic).unwrap();
    let mut w = base.branch();
    w.add_node("z").unwrap();
    w.add_edges([("z", refs[20_000], 1), (refs[10_000], "leaf", 1)])
        .unwrap();
    let target = w.commit("source and sink");
    let moved = index.at(&target).unwrap();
    let s = moved.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    assert_eq!(
        (
            s.searched_insertions,
            s.relabelled_components,
            s.scanned_edges
        ),
        (2, 3, 1),
        "{s:?}"
    );
    assert_eq!(moved.components(), strongly_connected_components(&target));
    assert!(moved.reaches("z", refs[29_999]).unwrap());
    assert!(!moved.reaches(refs[20_000], "z").unwrap());
    assert!(moved.reaches(refs[3], "leaf").unwrap());
    assert!(!moved.reaches("leaf", refs[0]).unwrap());
}

#[test]
fn wide_insertions_with_small_searches_stay_incremental() {
    // 400 chains of 100 nodes, then one chain of 4,000. The build orders each chain
    // contiguously, so an arc from the end of the first short chain to the start of the last
    // spans almost the whole topological order: its searches get the budget of wide arcs,
    // max(1024, (n + m) / 64) = 1,368 entries, but only walk the two chains.
    let mut g = Graph::directed();
    let mut chains: Vec<Vec<String>> = (0..400)
        .map(|c| (0..100).map(|i| format!("s{c:03}n{i:02}")).collect())
        .collect();
    chains.push((0..4_000).map(|i| format!("l{i:04}")).collect());
    for c in &chains {
        g.add_nodes(c).unwrap();
        for pair in c.windows(2) {
            g.add_edge(&pair[0], &pair[1], 1).unwrap();
        }
    }
    let base = g.commit("chains");
    let index = StrongComponents::build_with(&base, UpdatePolicy::Dynamic).unwrap();
    let mut w = base.branch();
    w.add_edge(&chains[0][99], &chains[399][0], 1).unwrap();
    let joined = w.commit("wide arc");
    let moved = index.at(&joined).unwrap();
    let s = moved.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    assert_eq!(s.searched_insertions, 1, "{s:?}");
    assert!(s.scanned_edges < 300, "{s:?}");
    assert!(moved.reaches(&chains[0][0], &chains[399][99]).unwrap());
    assert_eq!(moved.components(), strongly_connected_components(&joined));
    // Closing the long chain into a cycle needs searches through 4,000 nodes, but its label
    // interval is narrow, so they keep the budget of a quarter of the graph.
    let mut w = base.branch();
    w.add_edge(&chains[400][3_999], &chains[400][0], 1).unwrap();
    let ring = w.commit("long cycle");
    let moved = index.at(&ring).unwrap();
    let s = moved.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    assert_eq!(s.merged_components, 3_999, "{s:?}");
    assert_eq!(moved.component_size(&chains[400][7]).unwrap(), 4_000);
    assert_eq!(moved.components(), strongly_connected_components(&ring));
}

#[test]
fn exhausted_label_intervals_rebuild_and_restart() {
    // A bidirectional chain c00 <-> c01 <-> ... is one component. Removing c(k+1) -> c(k)
    // peels c(k) off; the rest keeps half of the label interval each time, so the 33rd split
    // cannot be placed and rebuilds; the next split is incremental again.
    let names: Vec<String> = (0..40).map(|i| format!("c{i:02}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut g = chain(&refs, 50);
    for w in refs.windows(2) {
        g.add_edge(w[1], w[0], 1).unwrap();
    }
    let mut index = StrongComponents::build_with(&g.commit(""), UpdatePolicy::Dynamic).unwrap();
    for k in 0..34 {
        g.remove_edge(refs[k + 1], refs[k]).unwrap();
        index = index.at(&g.commit(&format!("peel {k}"))).unwrap();
        let expected = if k == 32 {
            UpdateMode::Rebuild
        } else {
            UpdateMode::Incremental
        };
        assert_eq!(index.mode(), expected, "step {k}: {:?}", index.stats());
        assert_eq!(index.component_size(refs[39]).unwrap(), 39 - k, "step {k}");
        assert_eq!(index.component_count(), 50 + k + 2, "step {k}");
    }
    let reason = index.stats().reason.clone();
    assert_eq!(reason, None);
}

#[test]
fn self_loops_make_a_graph_cyclic() {
    let mut g = chain(&["a", "b"], 0);
    let v1 = StrongComponents::build_with(&g.commit(""), UpdatePolicy::Dynamic).unwrap();
    g.add_edge("b", "b", 0).unwrap();
    let v2 = v1.at(&g.commit("loop")).unwrap();
    assert!(v1.is_acyclic() && !v2.is_acyclic());
    assert_eq!(v2.component_count(), 2);
    g.remove_edge("b", "b").unwrap();
    let v3 = v2.at(&g.commit("no loop")).unwrap();
    assert!(v3.is_acyclic());
    assert_eq!(v3.mode(), UpdateMode::Incremental);
}

#[test]
fn errors_and_lineage_rules() {
    let mut u = Graph::undirected();
    u.add_node("a").unwrap();
    assert_eq!(
        StrongComponents::build(&u.commit("")).unwrap_err(),
        Error::RequiresDirected
    );
    let mut g = chain(&["a", "b"], 0);
    let base = g.commit("base");
    let index = StrongComponents::build(&base).unwrap();
    assert!(matches!(
        index.strongly_connected("a", "zz").unwrap_err(),
        Error::NodeNotFound(_)
    ));
    assert!(matches!(
        index.reaches("zz", "a").unwrap_err(),
        Error::NodeNotFound(_)
    ));
    let mut sibling = base.branch();
    sibling.add_edge("b", "a", 1).unwrap();
    let left = sibling.commit("left");
    g.add_node("c").unwrap();
    let right = g.commit("right");
    let at_left = index.at(&left).unwrap();
    assert!(matches!(
        at_left.at(&right).unwrap_err(),
        Error::NotDescendant { .. }
    ));
    assert!(matches!(
        at_left.at(&base).unwrap_err(),
        Error::NotDescendant { .. }
    ));
    let other = chain(&["a", "b"], 0).commit("");
    assert_eq!(index.at(&other).unwrap_err(), Error::UnrelatedLineage);
    assert_eq!(index.at(&base).unwrap().mode(), UpdateMode::Build);
    let switched = index.with_policy(UpdatePolicy::Dynamic);
    assert_eq!(
        (index.policy(), switched.policy()),
        (UpdatePolicy::Conservative, UpdatePolicy::Dynamic)
    );
    assert_eq!(switched.version_id(), index.version_id());
}

/// One random edit applied to both the workspace and the model.
fn random_edit(rng: &mut Rng, g: &mut Graph, model: &mut Model, next_id: &mut usize) {
    let nodes: Vec<String> = model.nodes.iter().cloned().collect();
    match rng.below(10) {
        0 => {
            let id = format!("n{next_id:03}");
            *next_id += 1;
            g.add_node(&id).unwrap();
            model.nodes.insert(id);
        }
        1 if nodes.len() > 2 => {
            let id = rng.pick(&nodes).clone();
            g.remove_node(&id).unwrap();
            model.nodes.remove(&id);
            model.edges.retain(|(u, v), _| u != &id && v != &id);
        }
        2..=4 if !model.edges.is_empty() => {
            let keys: Vec<(String, String)> = model.edges.keys().cloned().collect();
            let (u, v) = rng.pick(&keys).clone();
            g.remove_edge(&u, &v).unwrap();
            model.edges.remove(&(u, v));
        }
        _ if !nodes.is_empty() => {
            let u = rng.pick(&nodes).clone();
            let v = rng.pick(&nodes).clone();
            if !model.edges.contains_key(&(u.clone(), v.clone())) {
                g.add_edge(&u, &v, 1).unwrap();
                model.edges.insert((u, v), 1);
            }
        }
        _ => {}
    }
}

#[test]
fn random_histories_match_mutual_reachability_under_both_policies() {
    let mut totals = [0u64; 6];
    for seed in 0..60u64 {
        let mut rng = Rng::new(0x5CC0 + seed);
        let mut model = common::random_model(&mut rng, true, 10, 20, 1);
        for i in 0..12 {
            model.nodes.insert(format!("iso{i:02}"));
        }
        let mut g = model.build();
        let base = g.commit("base");
        let mut conservative = StrongComponents::build(&base).unwrap();
        let mut dynamic = StrongComponents::build_with(&base, UpdatePolicy::Dynamic).unwrap();
        let mut history: Vec<(Snapshot, Model)> = vec![(base, model.clone())];
        let mut next_id = 0;
        for step in 0..24 {
            for _ in 0..1 + rng.below(3) {
                random_edit(&mut rng, &mut g, &mut model, &mut next_id);
            }
            let snap = g.commit(&format!("step {step}"));
            let ctx = format!("seed {seed} step {step}");
            conservative = conservative.at(&snap).unwrap();
            dynamic = dynamic.at(&snap).unwrap();
            check(&model, &conservative, &format!("{ctx} conservative"));
            check(&model, &dynamic, &format!("{ctx} dynamic"));
            assert_eq!(ids(&dynamic), ids(&StrongComponents::build(&snap).unwrap()));
            // A multi-commit jump from a random ancestor.
            let (old, _) = &history[rng.below(history.len() as u64) as usize];
            let jump = StrongComponents::build_with(old, UpdatePolicy::Dynamic)
                .unwrap()
                .at(&snap)
                .unwrap();
            check(&model, &jump, &format!("{ctx} jump"));
            let s = dynamic.stats();
            totals[0] += u64::from(dynamic.mode() == UpdateMode::Incremental);
            totals[1] += s.merged_components;
            totals[2] += s.recomputed_components;
            totals[3] += s.verified_removals;
            totals[4] += s.searched_insertions;
            totals[5] += s.removed_nodes;
            history.push((snap, model.clone()));
        }
        // Every retained version still answers for its own content.
        let (old, old_model) = &history[history.len() / 2];
        check(old_model, &strong_components(old).unwrap(), "retained");
    }
    // The incremental machinery was exercised, not bypassed by rebuilds.
    assert!(totals.iter().all(|&t| t > 20), "{totals:?}");
}

#[test]
fn the_checks_of_a_wide_arcs_ends_use_its_own_budget() {
    // The build orders the clique a, then b, c and the clique z: a0 -> b spans one of four label
    // intervals. Once c -> a is gone nothing enters a, but finding that out reads 33 * 32 entries,
    // more than the 1,024 of a wide arc.
    let a: Vec<String> = (0..33).map(|i| format!("a{i}")).collect();
    let z: Vec<String> = (0..56).map(|i| format!("z{i}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(&a).unwrap();
    g.add_nodes(["b", "c"]).unwrap();
    g.add_nodes(&z).unwrap();
    for group in [&a, &z] {
        for u in group {
            for v in group.iter().filter(|v| *v != u) {
                g.add_edge(u, v, 1).unwrap();
            }
        }
    }
    g.add_edges(a.iter().map(|v| ("c", v.as_str(), 1))).unwrap();
    let index = StrongComponents::build_with(&g.commit(""), UpdatePolicy::Dynamic).unwrap();
    g.remove_edges(a.iter().map(|v| ("c", v.as_str()))).unwrap();
    g.add_edge("a0", "b", 1).unwrap();
    let target = g.commit("wide arc");
    let moved = index.at(&target).unwrap();
    let s = moved.stats();
    assert_eq!(
        (s.mode, s.searched_insertions),
        (UpdateMode::Rebuild, 1),
        "{s:?}"
    );
    assert!(
        s.reason.as_deref().unwrap().contains("a sixty-fourth"),
        "{s:?}"
    );
    let fresh = strong_components(&target).unwrap();
    assert_eq!(s.scanned_edges - fresh.stats().scanned_edges, 1_024);
    assert_eq!(moved.components(), fresh.components());
}

#[test]
fn a_component_that_keeps_its_label_is_not_relabelled() {
    // c is a sink: it moves into the upper half of the interval of b, which has a predecessor.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let index = StrongComponents::build(&g.commit("")).unwrap();
    g.add_edge("b", "c", 1).unwrap();
    let moved = index.at(&g.commit("sink")).unwrap();
    assert_eq!(
        moved.stats().relabelled_components,
        1,
        "{:?}",
        moved.stats()
    );
    assert_eq!(ids(&moved), [["a"], ["b"], ["c"]]);
    // x is a source, and the build orders y < x < w: x takes the lower half of the interval of y,
    // and y the upper half.
    let mut g = Graph::directed();
    g.add_nodes(["x", "w", "y"]).unwrap();
    g.add_edge("x", "w", 1).unwrap();
    let index = StrongComponents::build(&g.commit("")).unwrap();
    g.add_edge("x", "y", 1).unwrap();
    let moved = index.at(&g.commit("source")).unwrap();
    assert_eq!(
        moved.stats().relabelled_components,
        2,
        "{:?}",
        moved.stats()
    );
    assert!(moved.reaches("x", "y").unwrap());
}

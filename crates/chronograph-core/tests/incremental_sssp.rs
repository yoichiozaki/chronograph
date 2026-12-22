//! G3: persistent incremental single-source shortest paths.

mod common;

use chronograph_core::{
    Direction, Error, Graph, ShortestPaths, Snapshot, SsspOptions, UpdateMode, UpdatePolicy, sssp,
};
use common::{Model, Rng, assert_witness};

/// Asserts every distance equals Bellman-Ford on the model and every witness is valid.
fn check(p: &ShortestPaths, m: &Model, source: &str) {
    let expected = m.distances(source);
    for (node, d) in &expected {
        assert_eq!(
            p.distance_to(node).unwrap(),
            *d,
            "distance to {node} (mode {:?})",
            p.mode()
        );
        match (d, p.path_to(node).unwrap()) {
            (None, None) => {}
            (Some(d), Some(path)) => assert_witness(m, source, node, &path, *d),
            (d, path) => panic!("{node}: distance {d:?} but path {path:?}"),
        }
    }
}

/// Asserts the index agrees with a fresh build on every node (large graphs).
fn check_fresh(p: &ShortestPaths, snap: &Snapshot, source: &str) {
    let fresh = sssp(snap, source).unwrap();
    for n in snap.nodes() {
        assert_eq!(
            p.distance_to(&n).unwrap(),
            fresh.distance_to(&n).unwrap(),
            "node {n}"
        );
    }
}

fn model_with(nodes: &[&str], edges: &[(&str, &str, u64)], directed: bool) -> Model {
    let mut m = Model::new(directed);
    m.nodes.extend(nodes.iter().map(|s| s.to_string()));
    for (u, v, w) in edges {
        m.edges.insert(m.key(u, v), *w);
    }
    m
}

#[test]
fn counters_on_known_tiny_graphs() {
    let m = model_with(
        &["Tokyo", "Nagoya", "Osaka", "Fukuoka"],
        &[
            ("Tokyo", "Nagoya", 3),
            ("Nagoya", "Osaka", 2),
            ("Tokyo", "Osaka", 9),
            ("Osaka", "Fukuoka", 4),
        ],
        true,
    );
    let base = m.build().commit("base");
    let p = sssp(&base, "Tokyo").unwrap();
    let st = p.stats();
    assert_eq!(st.mode, UpdateMode::Build);
    assert_eq!(
        (st.version_steps, st.changed_edges, st.seed_checks),
        (0, 0, 0)
    );
    // Tokyo scans 2 arcs, Nagoya 1, Osaka 1, Fukuoka 0. Relaxations: Nagoya=3, Osaka=9,
    // Osaka=5 (improvement), Fukuoka=9. Pushes: source + 4; pops include the stale Osaka=9.
    assert_eq!((st.scanned_edges, st.successful_relaxations), (4, 4));
    assert_eq!((st.heap_pushes, st.heap_pops, st.changed_labels), (5, 5, 4));

    let mut g = base.branch();
    g.add_edge("Tokyo", "Fukuoka", 6).unwrap();
    let fast = p.at(&g.commit("express")).unwrap();
    let st = fast.stats();
    assert_eq!(st.mode, UpdateMode::Incremental);
    assert_eq!(
        (st.version_steps, st.changed_edges, st.seed_checks),
        (1, 1, 1)
    );
    assert_eq!(
        (
            st.successful_relaxations,
            st.changed_labels,
            st.heap_pushes,
            st.heap_pops
        ),
        (1, 1, 1, 1)
    );
    assert_eq!(st.scanned_edges, 0, "Fukuoka has no outgoing arcs");
    assert!(st.reason.is_none());

    // Empty commit: incremental, no work at all.
    let mut e = base.branch();
    let same = p.at(&e.commit("nothing")).unwrap();
    let st = same.stats();
    assert_eq!(st.mode, UpdateMode::Incremental);
    assert_eq!(st.version_steps, 1);
    assert_eq!(
        (
            st.changed_edges,
            st.seed_checks,
            st.scanned_edges,
            st.successful_relaxations,
            st.heap_pushes,
            st.copied_blocks
        ),
        (0, 0, 0, 0, 0, 0)
    );

    // Deletion: rebuild with a reason and full-build counters.
    let mut o = base.branch();
    o.remove_edge("Nagoya", "Osaka").unwrap();
    let slow = p.at(&o.commit("outage")).unwrap();
    let st = slow.stats();
    assert_eq!(st.mode, UpdateMode::Rebuild);
    assert!(
        st.reason.as_deref().unwrap().contains("removed"),
        "{:?}",
        st.reason
    );
    assert_eq!(
        (
            st.version_steps,
            st.changed_edges,
            st.scanned_edges,
            st.changed_labels
        ),
        (1, 1, 3, 4)
    );
    assert_eq!(slow.distance_to("Fukuoka").unwrap(), Some(13));
}

#[test]
fn same_version_invalid_targets_and_independent_repeats() {
    let m = model_with(&["a", "b", "c"], &[("a", "b", 4), ("b", "c", 4)], true);
    let base = m.build().commit("");
    let p = sssp(&base, "a").unwrap();
    let same = p.at(&base).unwrap();
    assert_eq!(same.version_id(), p.version_id());
    assert_eq!(same.mode(), UpdateMode::Build);
    let mut l = base.branch();
    l.add_edge("a", "c", 1).unwrap();
    let left = l.commit("left");
    let mut r = base.branch();
    r.set_weight("b", "c", 1).unwrap();
    let right = r.commit("right");
    let pl = p.at(&left).unwrap();
    // Sibling, ancestor and foreign targets are rejected without corrupting either index.
    assert!(matches!(
        pl.at(&right).unwrap_err(),
        Error::NotDescendant { .. }
    ));
    assert!(matches!(
        pl.at(&base).unwrap_err(),
        Error::NotDescendant { .. }
    ));
    let foreign = m.build().commit("");
    assert_eq!(p.at(&foreign).unwrap_err(), Error::UnrelatedLineage);
    assert_eq!(pl.distance_to("c").unwrap(), Some(1));
    assert_eq!(p.distance_to("c").unwrap(), Some(8));
    // Repeated advances from the parent stay independent.
    for _ in 0..3 {
        let x = p.at(&left).unwrap();
        let y = p.at(&right).unwrap();
        assert_eq!(x.distance_to("c").unwrap(), Some(1));
        assert_eq!(y.distance_to("c").unwrap(), Some(5));
        assert_eq!(p.distance_to("c").unwrap(), Some(8));
    }
}

#[test]
fn sibling_pair_survives_while_another_branch_advances_100_generations() {
    let mut rng = Rng::new(5);
    let mut m = common::random_model(&mut rng, true, 30, 60, 9);
    let base_model = m.clone();
    let base = m.build().commit("base");
    let p = sssp(&base, "v000").unwrap();
    let mut lm = m.clone();
    let mut l = base.branch();
    let key = ("v000".to_string(), "v029".to_string());
    if lm.edges.contains_key(&key) {
        l.set_weight("v000", "v029", 0).unwrap();
    } else {
        l.add_edge("v000", "v029", 0).unwrap();
    }
    lm.edges.insert(key, 0);
    let left = p.at(&l.commit("left")).unwrap();
    let mut rm = m.clone();
    let mut r = base.branch();
    let victim = rm.edges.keys().next().cloned().unwrap();
    rm.edges.remove(&victim);
    r.remove_edge(&victim.0, &victim.1).unwrap();
    let right = p.at(&r.commit("right")).unwrap();
    assert_eq!(right.mode(), UpdateMode::Rebuild);

    let mut g = base.branch();
    let mut idx = p.clone();
    let names: Vec<String> = m.nodes.iter().cloned().collect();
    let mut modes = std::collections::HashMap::new();
    for generation in 0..100 {
        let u = rng.pick(&names).clone();
        let v = rng.pick(&names).clone();
        let key = m.key(&u, &v);
        match (m.edges.get(&key).copied(), rng.below(5)) {
            (None, _) => {
                let w = rng.below(9);
                g.add_edge(&u, &v, w).unwrap();
                m.edges.insert(key, w);
            }
            (Some(_), 0) => {
                g.remove_edge(&u, &v).unwrap();
                m.edges.remove(&key);
            }
            (Some(w), 1) => {
                g.set_weight(&u, &v, w + 3).unwrap();
                m.edges.insert(key, w + 3);
            }
            (Some(w), _) => {
                g.set_weight(&u, &v, w / 2).unwrap();
                m.edges.insert(key, w / 2);
            }
        }
        let snap = g.commit(&format!("gen {generation}"));
        idx = idx.at(&snap).unwrap();
        *modes.entry(idx.mode()).or_insert(0) += 1;
        check(&idx, &m, "v000");
        assert_eq!(idx.stats().version_steps, 1);
    }
    assert!(
        modes.len() >= 2,
        "both incremental and rebuild steps expected: {modes:?}"
    );
    // The siblings and the parent were kept alive the whole time and are still correct.
    check(&left, &lm, "v000");
    check(&right, &rm, "v000");
    check(&p, &base_model, "v000");
}

#[test]
fn distant_descendant_with_added_nodes_in_one_jump() {
    let mut m = model_with(&["s", "a"], &[("s", "a", 5)], true);
    let base = m.build().commit("base");
    let p = sssp(&base, "s").unwrap();
    let mut g = base.branch();
    let mut prev = "a".to_string();
    for i in 0..50 {
        let n = format!("n{i:02}");
        g.add_node(&n).unwrap();
        g.add_edge(&prev, &n, (i % 4) as u64).unwrap();
        m.nodes.insert(n.clone());
        m.edges.insert((prev.clone(), n.clone()), (i % 4) as u64);
        if i % 10 == 9 {
            g.add_edge("s", &n, 7).unwrap();
            m.edges.insert(("s".into(), n.clone()), 7);
        }
        prev = n;
        g.commit(&format!("c{i}"));
    }
    let tip = g.commit("tip");
    let q = p.at(&tip).unwrap();
    assert_eq!(q.mode(), UpdateMode::Incremental);
    assert_eq!(q.stats().version_steps, 51);
    check(&q, &m, "s");
}

#[test]
fn reversed_chain_of_newly_inserted_arcs_propagates() {
    // x9 → x8 → ... → x0 inserted so that every tail is unreachable when first seeded.
    let mut nodes = vec!["s".to_string()];
    nodes.extend((0..10).map(|i| format!("x{i}")));
    let mut m = Model::new(true);
    m.nodes.extend(nodes.iter().cloned());
    let base = m.build().commit("isolated");
    let p = sssp(&base, "s").unwrap();
    let mut g = base.branch();
    for i in (0..9).rev() {
        let (u, v) = (format!("x{}", i + 1), format!("x{i}"));
        g.add_edge(&u, &v, 1).unwrap();
        m.edges.insert((u, v), 1);
    }
    g.add_edge("s", "x9", 2).unwrap();
    m.edges.insert(("s".into(), "x9".into()), 2);
    let q = p.at(&g.commit("chain")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Incremental);
    check(&q, &m, "s");
    assert_eq!(q.distance_to("x0").unwrap(), Some(11));
    assert_eq!(q.stats().changed_labels, 10);
    // Only the source's seed succeeds; the rest propagates through settled vertices.
    assert_eq!(q.stats().seed_checks, 10);
}

#[test]
fn complete_cascade_near_global_improvement_and_irrelevant_changes() {
    let n = 200;
    let mut m = Model::new(true);
    m.nodes.insert("s".into());
    for i in 0..n {
        m.nodes.insert(format!("c{i:03}"));
    }
    m.edges.insert(("s".into(), "c000".into()), 1000);
    for i in 1..n {
        m.edges
            .insert((format!("c{:03}", i - 1), format!("c{i:03}")), 1);
    }
    m.nodes.insert("dead".into());
    m.edges.insert(("dead".into(), "c100".into()), 50);
    let base = m.build().commit("");
    let p = sssp(&base, "s").unwrap();

    // Decreasing the entry arc improves every chain node (complete cascade).
    let mut g = base.branch();
    g.set_weight("s", "c000", 1).unwrap();
    let mut m2 = m.clone();
    m2.edges.insert(("s".into(), "c000".into()), 1);
    let q = p.at(&g.commit("cascade")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Incremental);
    assert_eq!(q.stats().changed_labels, n as u64);
    check(&q, &m2, "s");

    // A non-improving shortcut and a change inside an unreachable region change nothing.
    let mut g = base.branch();
    g.add_edge("s", "c150", 5000).unwrap();
    g.set_weight("dead", "c100", 0).unwrap();
    let mut m3 = m.clone();
    m3.edges.insert(("s".into(), "c150".into()), 5000);
    m3.edges.insert(("dead".into(), "c100".into()), 0);
    let r = p.at(&g.commit("irrelevant")).unwrap();
    assert_eq!(r.mode(), UpdateMode::Incremental);
    assert_eq!(
        (
            r.stats().changed_labels,
            r.stats().scanned_edges,
            r.stats().heap_pushes
        ),
        (0, 0, 0)
    );
    assert_eq!(r.stats().copied_blocks, 0);
    assert!(p.diff(&r).unwrap().is_empty());
    check(&r, &m3, "s");

    // Near-global improvement through a new hub.
    let mut g = base.branch();
    g.add_node("hub").unwrap();
    g.add_edge("s", "hub", 0).unwrap();
    let mut m4 = m.clone();
    m4.nodes.insert("hub".into());
    m4.edges.insert(("s".into(), "hub".into()), 0);
    for i in (0..n).step_by(10) {
        g.add_edge("hub", &format!("c{i:03}"), 2).unwrap();
        m4.edges.insert(("hub".into(), format!("c{i:03}")), 2);
    }
    let h = p.at(&g.commit("hub")).unwrap();
    assert_eq!(h.mode(), UpdateMode::Incremental);
    assert!(h.stats().changed_labels >= n as u64);
    check(&h, &m4, "s");
}

#[test]
fn growth_from_unreachable_and_new_zero_cost_cycles() {
    for directed in [true, false] {
        let mut m = model_with(
            &["s", "a", "p", "q", "r"],
            &[("s", "a", 1), ("p", "q", 0), ("q", "r", 0), ("r", "p", 0)],
            directed,
        );
        let base = m.build().commit("");
        let p = sssp(&base, "s").unwrap();
        assert_eq!(p.distance_to("q").unwrap(), None);
        let mut g = base.branch();
        g.add_edge("a", "q", 0).unwrap();
        g.add_node("t").unwrap();
        g.add_edge("r", "t", 0).unwrap();
        g.add_edge("t", "a", 0).unwrap(); // closes a zero-cost cycle a→q→r→t→a
        for (u, v) in [("a", "q"), ("r", "t"), ("t", "a")] {
            m.edges.insert(m.key(u, v), 0);
        }
        m.nodes.insert("t".into());
        let q = p.at(&g.commit("connect")).unwrap();
        assert_eq!(q.mode(), UpdateMode::Incremental);
        check(&q, &m, "s");
        for n in ["p", "q", "r", "t"] {
            assert_eq!(
                q.distance_to(n).unwrap(),
                Some(1),
                "directed={directed} node {n}"
            );
        }
    }
}

#[test]
fn nonmonotone_intermediate_commit_forces_a_conservative_rebuild() {
    let mut m = model_with(
        &["s", "a", "b"],
        &[("s", "a", 2), ("a", "b", 2), ("s", "b", 9)],
        true,
    );
    let base = m.build().commit("");
    let p = sssp(&base, "s").unwrap();
    let mut g = base.branch();
    g.set_weight("s", "a", 10).unwrap();
    let up = g.commit("up");
    g.set_weight("s", "a", 2).unwrap();
    let down = g.commit("down");
    let q = p.at(&down).unwrap();
    assert_eq!(q.mode(), UpdateMode::Rebuild);
    assert!(q.stats().reason.as_deref().unwrap().contains("increased"));
    assert_eq!(q.stats().version_steps, 2);
    check(&q, &m, "s");
    let mid = p.at(&up).unwrap();
    assert_eq!(mid.mode(), UpdateMode::Rebuild);
    let back = mid.at(&down).unwrap();
    assert_eq!(back.mode(), UpdateMode::Incremental);
    check(&back, &m, "s");
    m.edges.insert(("s".into(), "a".into()), 10);
    check(&mid, &m, "s");
}

#[test]
fn source_deletion_is_rejected_and_reinsertion_rebuilds() {
    let m = model_with(&["s", "a"], &[("s", "a", 1)], false);
    let base = m.build().commit("");
    let p = sssp(&base, "s").unwrap();
    let mut g = base.branch();
    g.remove_node("s").unwrap();
    let gone = g.commit("no source");
    assert_eq!(p.at(&gone).unwrap_err(), Error::SourceMissing("s".into()));
    assert_eq!(p.distance_to("a").unwrap(), Some(1));
    g.add_node("s").unwrap();
    let back = g.commit("source back");
    let q = p.at(&back).unwrap();
    assert_eq!(q.mode(), UpdateMode::Rebuild);
    assert_eq!(q.distance_to("a").unwrap(), None);
}

#[test]
fn insertions_inside_an_unreachable_component_scan_nothing() {
    // 12,000 nodes: a 6,000-node reachable grid-like ring around the source and a 6,000-node
    // component that the source cannot reach.
    let half = 6_000usize;
    let mut g = Graph::directed();
    g.add_nodes((0..half).map(|i| format!("r{i:05}"))).unwrap();
    g.add_nodes((0..half).map(|i| format!("u{i:05}"))).unwrap();
    let mut edges = Vec::new();
    for i in 0..half {
        edges.push((
            format!("r{i:05}"),
            format!("r{:05}", (i + 1) % half),
            1 + (i % 5) as u64,
        ));
        edges.push((
            format!("r{i:05}"),
            format!("r{:05}", (i * 37 + 11) % half),
            3,
        ));
        edges.push((format!("u{i:05}"), format!("u{:05}", (i + 1) % half), 2));
    }
    edges.sort();
    edges.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
    g.add_edges(edges).unwrap();
    let base = g.commit("base");
    let p = sssp(&base, "r00000").unwrap();
    assert!(p.stats().scanned_edges > 10_000);
    let mut w = base.branch();
    w.add_edges((0..200).map(|i| {
        (
            format!("u{i:05}"),
            format!("u{:05}", (i * 13 + 500) % half),
            0,
        )
    }))
    .unwrap();
    w.set_weight("u00010", "u00011", 0).unwrap();
    let after = w.commit("unreachable edits");
    let q = p.at(&after).unwrap();
    let st = q.stats();
    assert_eq!(st.mode, UpdateMode::Incremental, "no full rebuild");
    assert_eq!(st.changed_edges, 201);
    assert_eq!(
        (
            st.scanned_edges,
            st.heap_pushes,
            st.heap_pops,
            st.changed_labels
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(st.copied_blocks, 0);
    let share = q.label_sharing(&p);
    assert_eq!(share.leaves, share.shared_leaves, "label trie fully shared");
    check_fresh(&q, &after, "r00000");
}

#[test]
fn local_improvement_shares_untouched_label_regions() {
    let n = 20_000usize;
    let mut g = Graph::undirected();
    g.add_nodes((0..n).map(|i| format!("n{i:05}"))).unwrap();
    g.add_edges((1..n).map(|i| (format!("n{:05}", i - 1), format!("n{i:05}"), 1)))
        .unwrap();
    let base = g.commit("path graph");
    let p = sssp(&base, "n00000").unwrap();
    let mut w = base.branch();
    // A shortcut deep in the path improves only a short local stretch.
    w.add_edge("n19990", "n19999", 3).unwrap();
    let q = p.at(&w.commit("shortcut")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Incremental);
    assert!(q.stats().changed_labels <= 3, "{:?}", q.stats());
    let share = q.label_sharing(&p);
    assert!(share.leaves - share.shared_leaves <= 2, "{share:?}");
    assert!(q.stats().copied_blocks <= 8, "{:?}", q.stats());
    check_fresh(&q, &w.commit("again"), "n00000");
}

#[test]
fn dense_switch_happens_at_the_write_threshold() {
    // An update moves to the dense array at its max(256, bound / 16)-th label write: 256 for 401
    // handles, 500 for 8,001.
    for (n, threshold) in [(400usize, 256usize), (8_000, 500)] {
        let chain: Vec<String> = (0..n).map(|i| format!("c{i:04}")).collect();
        let mut g = Graph::directed();
        g.add_node("s").unwrap();
        g.add_nodes(chain.iter().map(String::as_str)).unwrap();
        g.add_edge("s", &chain[0], 10).unwrap();
        g.add_edges(chain.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
            .unwrap();
        let base = g.commit("chain");
        let p = sssp(&base, "s").unwrap();
        for improved in [threshold - 1, threshold] {
            // A free arc into the chain improves exactly its last `improved` labels, one write
            // each.
            let entry = n - improved;
            let mut w = base.branch();
            w.add_edge("s", &chain[entry], 0).unwrap();
            let q = p.at(&w.commit("shortcut")).unwrap();
            let st = q.stats();
            let ctx = format!("{n} nodes, {improved} improved: {st:?}");
            assert_eq!(st.mode, UpdateMode::Incremental, "{ctx}");
            let writes = improved as u64;
            assert_eq!(
                (st.changed_labels, st.successful_relaxations),
                (writes, writes)
            );
            assert_eq!(st.densified, improved == threshold, "{ctx}");
            for (i, id) in chain.iter().enumerate() {
                let expected = if i < entry { 10 + i } else { i - entry };
                assert_eq!(q.distance_to(id).unwrap(), Some(expected as u128), "{ctx}");
            }
            assert_eq!(p.diff(&q).unwrap().len(), improved, "{ctx}");
        }
    }
}

#[test]
fn random_histories_across_the_dense_switch_match_bellman_ford() {
    // A 700-node ring with a few expensive chords: updates that improve many labels cross the
    // 256-write switch at varying points of their propagation; the results must not depend on
    // where.
    for directed in [true, false] {
        for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
            let mut rng = Rng::new(if directed { 5 } else { 6 });
            let names: Vec<String> = (0..700).map(|i| format!("n{i:03}")).collect();
            let mut m = Model::new(directed);
            m.nodes.extend(names.iter().cloned());
            for (i, u) in names.iter().enumerate() {
                let key = m.key(u, &names[(i + 1) % names.len()]);
                m.edges.insert(key, 1 + rng.below(3));
            }
            for _ in 0..60 {
                let (u, v) = (rng.pick(&names).clone(), rng.pick(&names).clone());
                if u != v {
                    let key = m.key(&u, &v);
                    let w = 100 + rng.below(200);
                    m.edges.entry(key).or_insert(w);
                }
            }
            let base = m.build().commit("base");
            let opts = SsspOptions::new().with_policy(policy);
            let index = ShortestPaths::build_with(&base, "n000", opts).unwrap();
            let mut history = vec![(base, m, index)];
            let (mut incremental, mut densified) = (0, 0);
            for step in 0..40 {
                let (parent, mut model, index) =
                    history[rng.below(history.len() as u64) as usize].clone();
                let mut g = parent.branch();
                for _ in 0..1 + rng.below(3) {
                    let edges: Vec<((String, String), u64)> =
                        model.edges.iter().map(|(k, w)| (k.clone(), *w)).collect();
                    let ((u, v), w) = rng.pick(&edges).clone();
                    match rng.below(4) {
                        // A free or cheap shortcut from near the root: a large cascade.
                        0 => {
                            let from = names[rng.below(3) as usize].clone();
                            let to = rng.pick(&names).clone();
                            let key = model.key(&from, &to);
                            if from != to && !model.edges.contains_key(&key) {
                                let w = rng.below(3);
                                g.add_edge(&from, &to, w).unwrap();
                                model.edges.insert(key, w);
                            }
                        }
                        // A much cheaper existing edge.
                        1 => {
                            let nw = w / (2 + rng.below(4));
                            if nw != w {
                                g.set_weight(&u, &v, nw).unwrap();
                                model.edges.insert((u, v), nw);
                            }
                        }
                        // Removals and increases are repaired by the dynamic policy only.
                        2 if policy == UpdatePolicy::Dynamic => {
                            g.remove_edge(&u, &v).unwrap();
                            model.edges.remove(&(u, v));
                        }
                        3 if policy == UpdatePolicy::Dynamic => {
                            let nw = w + 1 + rng.below(20);
                            g.set_weight(&u, &v, nw).unwrap();
                            model.edges.insert((u, v), nw);
                        }
                        _ => {}
                    }
                }
                let snap = g.commit(&format!("s{step}"));
                let next = index.at(&snap).unwrap();
                let st = next.stats();
                incremental += usize::from(st.mode == UpdateMode::Incremental);
                densified += usize::from(st.densified);
                check(&next, &model, "n000");
                history.push((snap, model, next));
            }
            assert!(
                densified >= 5 && incremental >= 30,
                "{directed} {policy}: {incremental} incremental updates, {densified} crossed the \
                 switch"
            );
        }
    }
}

#[test]
fn random_histories_match_bellman_ford_and_are_deterministic() {
    for directed in [true, false] {
        let run = |seed: u64| -> Vec<Vec<Option<Vec<String>>>> {
            let mut rng = Rng::new(seed);
            let names: Vec<String> = (0..9).map(|i| format!("v{i}")).collect();
            let mut m = Model::new(directed);
            m.nodes.extend(names.iter().cloned());
            let root = m.build().commit("root");
            let mut history = vec![(root.clone(), m, sssp(&root, "v0").unwrap())];
            let mut witnesses = Vec::new();
            for step in 0..300 {
                let (parent, model, index) =
                    history[rng.below(history.len() as u64) as usize].clone();
                let mut model = model;
                let mut g = parent.branch();
                for _ in 0..1 + rng.below(3) {
                    let u = rng.pick(&names).clone();
                    let v = rng.pick(&names).clone();
                    let key = model.key(&u, &v);
                    let roll = rng.below(10);
                    if u != "v0" && roll == 0 && model.nodes.contains(&u) {
                        g.remove_node(&u).unwrap();
                        model.nodes.remove(&u);
                        model.edges.retain(|(a, b), _| a != &u && b != &u);
                    } else if roll == 1 && !model.nodes.contains(&u) {
                        g.add_node(&u).unwrap();
                        model.nodes.insert(u.clone());
                    } else if model.nodes.contains(&u) && model.nodes.contains(&v) {
                        match model.edges.get(&key).copied() {
                            None => {
                                let w = rng.below(6);
                                g.add_edge(&u, &v, w).unwrap();
                                model.edges.insert(key, w);
                            }
                            Some(_) if roll == 2 => {
                                g.remove_edge(&u, &v).unwrap();
                                model.edges.remove(&key);
                            }
                            Some(w) => {
                                let nw = if roll < 5 { w + 1 } else { w.saturating_sub(2) };
                                g.set_weight(&u, &v, nw).unwrap();
                                model.edges.insert(key, nw);
                            }
                        }
                    }
                }
                let snap = g.commit(&format!("s{step}"));
                let next = index.at(&snap).unwrap();
                check(&next, &model, "v0");
                witnesses.push(
                    names
                        .iter()
                        .map(|n| {
                            next.path_to(n)
                                .ok()
                                .flatten()
                                .map(|p| p.iter().map(|s| s.to_string()).collect())
                        })
                        .collect(),
                );
                // Recheck a random retained ancestor or sibling index.
                let (_, om, oi) = &history[rng.below(history.len() as u64) as usize];
                check(oi, om, "v0");
                history.push((snap, model, next));
            }
            witnesses
        };
        let a = run(77);
        let b = run(77);
        assert_eq!(a, b, "same schedule must yield identical witnesses");
    }
}

#[test]
fn equal_cost_witnesses_do_not_depend_on_interning_order() {
    // s → a → t and s → b → t cost the same. The arcs into t arrive in one commit, so both are
    // improvement seeds for t; a discarded sibling that interned "b" first gives b the lower
    // handle, which must not change which seed wins.
    for directed in [true, false] {
        for direction in [Direction::Forward, Direction::Reverse] {
            for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
                for ranks in [false, true] {
                    let opts = SsspOptions::new()
                        .with_policy(policy)
                        .with_direction(direction);
                    let root = if direction == Direction::Forward && directed {
                        "s"
                    } else {
                        "t"
                    };
                    let mut seen = Vec::new();
                    for sibling in [false, true] {
                        let mut g = Graph::new(directed);
                        g.add_nodes(["s", "t"]).unwrap();
                        let start = g.commit("root");
                        if sibling {
                            start.branch().add_node("b").unwrap();
                        }
                        g.add_nodes(["a", "b"]).unwrap();
                        g.add_edges([("s", "a", 1), ("s", "b", 1)]).unwrap();
                        let p = g.commit("p");
                        g.add_edges([("a", "t", 1), ("b", "t", 1)]).unwrap();
                        // A new ID, so the rank table of the build on p does not cover q.
                        g.add_node("z").unwrap();
                        let q = g.commit("q");
                        let index = ShortestPaths::build_with(&p, root, opts).unwrap();
                        if ranks {
                            // A build on q caches a rank table that covers it.
                            sssp(&q, "s").unwrap();
                        }
                        let moved = index.at(&q).unwrap();
                        assert_eq!(moved.mode(), UpdateMode::Incremental);
                        let other = if root == "s" { "t" } else { "s" };
                        seen.push((moved.tree(), moved.path_to(other).unwrap()));
                    }
                    let ctx = format!("{directed} {direction:?} {policy:?} ranks {ranks}");
                    assert_eq!(seen[0], seen[1], "{ctx}");
                    let path: Vec<&str> =
                        seen[0].1.as_ref().unwrap().iter().map(|x| &**x).collect();
                    assert!(path.contains(&"a"), "{ctx}: {path:?}");
                }
            }
        }
    }
}

//! Weak connectivity of directed graphs and the dynamic update policy for connectivity, checked
//! against plain traversals of the model (`tests/common`).

mod common;

use std::collections::BTreeSet;

use chronograph_core::{
    Components, ConnectivityOptions, Error, Graph, Snapshot, UpdateMode, UpdatePolicy,
};
use common::{Model, Rng};

fn opts(policy: UpdatePolicy, weak: bool) -> ConnectivityOptions {
    ConnectivityOptions::new()
        .with_policy(policy)
        .with_weak(weak)
}

/// Every pair of nodes, the component sizes and the exported component lists against the model.
fn check(m: &Model, c: &Components) {
    let mut expected: Vec<Vec<String>> = Vec::new();
    let mut seen = BTreeSet::new();
    for n in &m.nodes {
        if seen.contains(n) {
            continue;
        }
        let comp = m.component(n);
        seen.extend(comp.iter().cloned());
        expected.push(comp.into_iter().collect());
    }
    expected.sort();
    let got: Vec<Vec<String>> = c
        .components()
        .into_iter()
        .map(|g| g.iter().map(|s| s.to_string()).collect())
        .collect();
    assert_eq!(got, expected, "components()");
    assert_eq!(c.component_count(), expected.len());
    for comp in &expected {
        for a in comp {
            assert_eq!(c.component_size(a).unwrap(), comp.len());
            assert_eq!(*c.representative(a).unwrap(), comp[0]);
            for b in &m.nodes {
                assert_eq!(c.connected(a, b).unwrap(), comp.contains(b), "{a} {b}");
            }
        }
    }
}

fn ring(n: usize, directed: bool) -> (Snapshot, Model) {
    let mut m = Model::new(directed);
    let id = |i: usize| format!("n{i:05}");
    for i in 0..n {
        m.nodes.insert(id(i));
        let key = m.key(&id(i), &id((i + 1) % n));
        m.edges.insert(key, 1);
    }
    (m.build().commit("ring"), m)
}

#[test]
fn directed_graphs_need_an_explicit_weak_request() {
    let (snap, m) = ring(6, true);
    assert!(matches!(
        Components::build(&snap),
        Err(Error::RequiresUndirected)
    ));
    let c = Components::build_with(&snap, opts(UpdatePolicy::Conservative, true)).unwrap();
    assert!(c.options().weak);
    check(&m, &c);
    // One arc pointing "backwards" still joins weakly.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("b", "a", 1).unwrap();
    let c = Components::build_with(&g.commit(""), opts(UpdatePolicy::Conservative, true)).unwrap();
    assert!(c.connected("a", "b").unwrap() && !c.connected("a", "c").unwrap());
}

#[test]
fn redundant_edge_removal_stays_incremental() {
    let (snap, mut m) = ring(8, false);
    let c = Components::build_with(&snap, opts(UpdatePolicy::Dynamic, false)).unwrap();
    let mut g = snap.branch();
    g.remove_edge("n00002", "n00003").unwrap();
    let next = c.at(&g.commit("cut one ring edge")).unwrap();
    m.edges.remove(&("n00002".into(), "n00003".into()));
    check(&m, &next);
    let s = next.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert_eq!(s.reason, None);
    assert_eq!((s.verified_removals, s.unions, s.copied_blocks), (1, 0, 0));
    // The two endpoints reach each other around the rest of the ring (7 edges).
    assert!(s.scanned_edges >= 7, "{s:?}");
    // The conservative policy rebuilds the same change.
    let conservative = c
        .with_policy(UpdatePolicy::Conservative)
        .at(next.snapshot())
        .unwrap();
    assert_eq!(conservative.mode(), UpdateMode::Rebuild);
}

#[test]
fn bridges_isolated_nodes_and_budgets() {
    // Path a - b - c plus isolated d and a self-looped e.
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d", "e"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("e", "e", 1)])
        .unwrap();
    let base = g.commit("");
    let c = Components::build_with(&base, opts(UpdatePolicy::Dynamic, false)).unwrap();
    assert_eq!(c.component_count(), 3);

    let mut w = base.branch();
    w.remove_edge("a", "b").unwrap();
    let cut = c.at(&w.commit("bridge")).unwrap();
    assert_eq!(cut.mode(), UpdateMode::Rebuild);
    assert!(
        cut.stats()
            .reason
            .as_ref()
            .unwrap()
            .contains("disconnected")
    );
    assert!(!cut.connected("a", "b").unwrap());

    let mut w = base.branch();
    w.remove_node("d").unwrap();
    w.remove_node("e").unwrap();
    let gone = c.at(&w.commit("isolated nodes")).unwrap();
    assert_eq!(gone.mode(), UpdateMode::Incremental);
    assert_eq!(gone.stats().removed_nodes, 2);
    assert_eq!(gone.component_count(), 1);
    assert!(matches!(
        gone.connected("d", "a"),
        Err(Error::NodeNotFound(_))
    ));
    // Re-adding a removed isolated node starts a fresh singleton.
    w.add_node("d").unwrap();
    let back = gone.at(&w.commit("d again")).unwrap();
    assert_eq!(
        (back.mode(), back.component_count()),
        (UpdateMode::Incremental, 2)
    );

    let mut w = base.branch();
    w.remove_node("b").unwrap();
    let hub = c.at(&w.commit("hub gone")).unwrap();
    assert_eq!(hub.mode(), UpdateMode::Rebuild);
    assert!(
        hub.stats()
            .reason
            .as_ref()
            .unwrap()
            .contains("incident edges")
    );
    assert_eq!(hub.component_count(), 4);

    // A huge ring: the endpoints of a removed edge are connected only the long way round,
    // which exceeds the search budget (a quarter of nodes plus edges).
    let (big, _) = ring(10_000, false);
    let c = Components::build_with(&big, opts(UpdatePolicy::Dynamic, false)).unwrap();
    let mut w = big.branch();
    w.remove_edge("n00000", "n00001").unwrap();
    let r = c.at(&w.commit("")).unwrap();
    assert_eq!(r.mode(), UpdateMode::Rebuild);
    assert!(
        r.stats().reason.as_ref().unwrap().contains("budget"),
        "{:?}",
        r.stats()
    );
    assert_eq!(r.component_count(), 1);
}

#[test]
fn random_version_trees_match_traversal_for_every_policy() {
    let pool: Vec<String> = (0..14).map(|i| format!("v{i:03}")).collect();
    let mut incremental_removals = 0;
    for (directed, seed) in [(false, 5u64), (true, 6)] {
        let mut rng = Rng::new(seed);
        let mut m = common::random_model(&mut rng, directed, 10, 12, 3);
        let snap = m.build().commit("root");
        let configs = [UpdatePolicy::Conservative, UpdatePolicy::Dynamic];
        let first: Vec<Components> = configs
            .iter()
            .map(|&p| Components::build_with(&snap, opts(p, directed)).unwrap())
            .collect();
        let mut history = vec![(snap, m.clone(), first)];
        for step in 0..300 {
            let (parent, pm, prior) = history[rng.below(history.len() as u64) as usize].clone();
            m = pm;
            let mut w = parent.branch();
            for _ in 0..1 + rng.below(3) {
                let nodes: Vec<String> = m.nodes.iter().cloned().collect();
                match rng.below(8) {
                    0 => {
                        let n = rng.pick(&pool).clone();
                        if m.nodes.insert(n.clone()) {
                            w.add_node(&n).unwrap();
                        }
                    }
                    1 if !nodes.is_empty() => {
                        let n = rng.pick(&nodes).clone();
                        w.remove_node(&n).unwrap();
                        m.nodes.remove(&n);
                        m.edges.retain(|(u, v), _| *u != n && *v != n);
                    }
                    2..=4 if !m.edges.is_empty() => {
                        let keys: Vec<(String, String)> = m.edges.keys().cloned().collect();
                        let (u, v) = rng.pick(&keys).clone();
                        w.remove_edge(&u, &v).unwrap();
                        m.edges.remove(&(u, v));
                    }
                    _ if !nodes.is_empty() => {
                        let (u, v) = (rng.pick(&nodes).clone(), rng.pick(&nodes).clone());
                        if let std::collections::btree_map::Entry::Vacant(slot) =
                            m.edges.entry(m.key(&u, &v))
                        {
                            w.add_edge(&u, &v, 1).unwrap();
                            slot.insert(1);
                        }
                    }
                    _ => {}
                }
            }
            let v = w.commit(&format!("step {step}"));
            let mut next = Vec::new();
            for (idx, &policy) in prior.iter().zip(&configs) {
                let c = idx.at(&v).unwrap();
                check(&m, &c);
                assert_eq!(c.policy(), policy);
                if policy == UpdatePolicy::Dynamic
                    && c.mode() == UpdateMode::Incremental
                    && c.stats().verified_removals > 0
                {
                    incremental_removals += 1;
                }
                next.push(c);
            }
            history.push((v, m.clone(), next));
        }
    }
    assert!(incremental_removals > 50, "{incremental_removals}");
}

#[test]
fn weak_reconnection_visits_neighbors_in_id_order() {
    // Each search reads a's only neighbor c, then c before y at b, in either direction.
    // Reading outgoing arcs first would spend 1,025 entries for the last case (budget 1,024).
    let mut observed = Vec::new();
    for (copies, reversed) in [(1, 0), (1, 1), (342, 340), (342, 341)] {
        let mut g = Graph::directed();
        let mut cuts = Vec::new();
        let mut expected: Vec<Vec<std::sync::Arc<str>>> = Vec::new();
        for i in 0..copies {
            let [a, b, c, y] = ["a", "b", "c", "y"].map(|id| format!("{id}{i:03}"));
            g.add_nodes([&y, &c, &b, &a]).unwrap();
            let (u, v) = if i < reversed { (&c, &b) } else { (&b, &c) };
            g.add_edges([(&*a, &*b, 1), (&*a, &*c, 1), (u, v, 1), (&*b, &*y, 1)])
                .unwrap();
            cuts.push((a.clone(), b.clone()));
            expected.push(vec![a.into(), b.into(), c.into(), y.into()]);
        }
        let index =
            Components::build_with(&g.commit("base"), opts(UpdatePolicy::Dynamic, true)).unwrap();
        for (a, b) in cuts {
            g.remove_edge(&a, &b).unwrap();
        }
        let moved = index.at(&g.commit("cut")).unwrap();
        assert_eq!(moved.components(), expected);
        let s = moved.stats();
        observed.push((s.mode, s.verified_removals, s.scanned_edges));
    }
    let incremental = UpdateMode::Incremental;
    assert_eq!(
        observed,
        [
            (incremental, 1, 2),
            (incremental, 1, 2),
            (incremental, 342, 684),
            (incremental, 342, 684)
        ]
    );
}

#[test]
fn projected_work_ties_favor_the_first_endpoint() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d", "e"]).unwrap();
    g.add_edges([
        ("a", "b", 1),
        ("a", "c", 1),
        ("c", "b", 1),
        ("b", "d", 1),
        ("b", "e", 1),
    ])
    .unwrap();
    let index =
        Components::build_with(&g.commit("base"), opts(UpdatePolicy::Dynamic, false)).unwrap();
    g.remove_edge("a", "b").unwrap();
    let moved = index.at(&g.commit("cut")).unwrap();
    // After a reads c, both sides project three entries. The first reads a and b at c.
    assert_eq!(moved.stats().scanned_edges, 3);
}

#[test]
fn reconnection_searches_charge_every_entry_they_examine() {
    // Removing every hub -> leaf arc of a reciprocal star: each search finds the leaf's arc to the
    // hub, its only entry, before it touches the hub's 1,200. The successful searches count too,
    // so 1,200 of them exhaust the shared budget of max(1024, (bound + m) / 4) = 1,024 entries.
    let leaves: Vec<String> = (0..1200).map(|i| format!("{i:04}")).collect();
    let mut g = Graph::directed();
    g.add_node("hub").unwrap();
    g.add_nodes(&leaves).unwrap();
    for leaf in &leaves {
        g.add_edge("hub", leaf, 1).unwrap();
        g.add_edge(leaf, "hub", 1).unwrap();
    }
    let star = g.commit("reciprocal star");
    let index = Components::build_with(&star, opts(UpdatePolicy::Dynamic, true)).unwrap();
    for leaf in &leaves {
        g.remove_edge("hub", leaf).unwrap();
    }
    let target = g.commit("one direction");
    let moved = index.at(&target).unwrap();
    let fresh = Components::build_with(&target, opts(UpdatePolicy::Dynamic, true)).unwrap();
    let stats = moved.stats();
    assert_eq!(stats.mode, UpdateMode::Rebuild);
    let reason = stats.reason.as_deref().unwrap_or("");
    assert!(reason.contains("exceeded its budget"), "{reason}");
    // The searches examined exactly the budget; the rebuild then read every entry once.
    assert_eq!(stats.scanned_edges, 1024 + fresh.stats().scanned_edges);
    assert_eq!(moved.components(), fresh.components());
    // 600 triangles losing one edge each: every search succeeds after 2 entries (the third node
    // from both endpoints), within the budget alone but not all together.
    let mut g = Graph::undirected();
    let mut triangles = Vec::new();
    for i in 0..600 {
        let (a, b, c) = (format!("a{i:03}"), format!("b{i:03}"), format!("c{i:03}"));
        g.add_nodes([&a, &b, &c]).unwrap();
        g.add_edges([(&*a, &*b, 1), (&*b, &*c, 1), (&*a, &*c, 1)])
            .unwrap();
        triangles.push((a, b));
    }
    let base = g.commit("triangles");
    let index = Components::build_with(&base, opts(UpdatePolicy::Dynamic, false)).unwrap();
    for (a, b) in &triangles[..500] {
        g.remove_edge(a, b).unwrap();
    }
    let fits = g.commit("500 removals");
    let kept = index.at(&fits).unwrap();
    assert_eq!(kept.mode(), UpdateMode::Incremental);
    assert_eq!(kept.stats().verified_removals, 500);
    assert_eq!(kept.stats().scanned_edges, 1000);
    for (a, b) in &triangles[500..] {
        g.remove_edge(a, b).unwrap();
    }
    let all = g.commit("600 removals");
    let moved = index.at(&all).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    let reason = moved.stats().reason.as_deref().unwrap_or("");
    assert!(reason.contains("exceeded its budget"), "{reason}");
    let fresh = Components::build_with(&all, opts(UpdatePolicy::Dynamic, false)).unwrap();
    assert_eq!(moved.components(), fresh.components());
    assert_eq!(
        moved.stats().scanned_edges,
        1024 + fresh.stats().scanned_edges
    );
}

#[test]
fn a_removal_costs_the_same_whatever_other_branches_interned() {
    // The edge between a hub of 1,102 neighbors and a leaf goes; the way around it is leaf - z -
    // hub. The search reads the leaf's list and finds the hub in that of z, both after dropped
    // siblings that saw the two endpoints in either order and in a loaded copy.
    let leaves: Vec<String> = (0..1100).map(|i| i.to_string()).collect();
    for order in [["hub", "leaf"], ["leaf", "hub"]] {
        let root = Graph::undirected().commit("root");
        root.branch().add_nodes(order).unwrap();
        let mut g = root.branch();
        g.add_nodes(["hub", "leaf", "z"]).unwrap();
        g.add_nodes(&leaves).unwrap();
        g.add_edges(leaves.iter().map(|l| ("hub", l.as_str(), 1)))
            .unwrap();
        g.add_edges([("hub", "leaf", 1), ("hub", "z", 1), ("leaf", "z", 1)])
            .unwrap();
        let base = g.commit("base");
        let loaded = Snapshot::from_bytes(&base.to_bytes()).unwrap();
        for base in [base, loaded] {
            let index = Components::build_with(&base, opts(UpdatePolicy::Dynamic, false)).unwrap();
            let mut w = base.branch();
            w.remove_edge("hub", "leaf").unwrap();
            let moved = index.at(&w.commit("cut")).unwrap();
            let s = moved.stats();
            assert_eq!(
                (s.mode, s.scanned_edges, s.verified_removals),
                (UpdateMode::Incremental, 2, 1),
                "{order:?}: {s:?}"
            );
            assert_eq!(moved.component_count(), 1);
        }
    }
    // Of several removals that need a rebuild, the reason names the first one in ID order: an
    // arc from tail to head, an edge with its smaller ID first.
    for order in [["a", "b", "c", "d"], ["d", "c", "b", "a"]] {
        for directed in [true, false] {
            let mut g = Graph::new(directed);
            g.add_nodes(order).unwrap();
            g.add_edges([("d", "c", 1), ("b", "a", 1)]).unwrap();
            let policy = opts(UpdatePolicy::Dynamic, directed);
            let index = Components::build_with(&g.commit("two edges"), policy).unwrap();
            let mut w = g.commit("").branch();
            w.remove_edges([("d", "c"), ("b", "a")]).unwrap();
            let moved = index.at(&w.commit("no edges")).unwrap();
            let edge = if directed {
                r#"("b", "a")"#
            } else {
                r#"("a", "b")"#
            };
            let expected = format!("removing edge {edge} disconnected its component");
            assert_eq!(moved.stats().reason, Some(expected));
            g.remove_nodes(["d", "a"]).unwrap();
            let moved = index.at(&g.commit("two nodes")).unwrap();
            let expected = r#"node "a" with incident edges removed"#;
            assert_eq!(moved.stats().reason.as_deref(), Some(expected));
        }
    }
}

#[test]
fn a_search_from_a_bridge_costs_at_most_twice_the_smaller_side() {
    // A path of 100 nodes hangs on a clique of 60. The search from the path's end empties its
    // side, 198 entries, before the clique's side has examined more than that.
    let mut g = Graph::undirected();
    let clique: Vec<String> = (0..60).map(|i| format!("k{i:02}")).collect();
    let path: Vec<String> = (0..100).map(|i| format!("p{i:02}")).collect();
    g.add_nodes(clique.iter().chain(&path)).unwrap();
    for (i, u) in clique.iter().enumerate() {
        g.add_edges(clique[..i].iter().map(|v| (u.as_str(), v.as_str(), 1)))
            .unwrap();
    }
    g.add_edges(path.windows(2).map(|p| (p[0].as_str(), p[1].as_str(), 1)))
        .unwrap();
    g.add_edge("k00", "p00", 1).unwrap();
    let base = g.commit("connected");
    let index = Components::build_with(&base, opts(UpdatePolicy::Dynamic, false)).unwrap();
    g.remove_edge("k00", "p00").unwrap();
    let target = g.commit("apart");
    let moved = index.at(&target).unwrap();
    let fresh = Components::build_with(&target, opts(UpdatePolicy::Dynamic, false)).unwrap();
    let searched = moved.stats().scanned_edges - fresh.stats().scanned_edges;
    assert!((198..=2 * 198).contains(&searched), "{searched}");
    assert_eq!(moved.component_count(), 2);
    assert!(
        moved
            .stats()
            .reason
            .as_deref()
            .unwrap()
            .contains("disconnected")
    );
}

#[test]
fn removed_nodes_are_checked_in_the_union_find() {
    for weak in [false, true] {
        // The first leaf has the smallest ID, so the build roots the star there and the hub sits
        // one parent link below it. Whether the removed hub had incident edges is read from
        // that link and the component size, not from the hub's 1,000 adjacency entries.
        let leaves: Vec<String> = (0..1000).map(|i| format!("a{i:04}")).collect();
        let mut g = Graph::new(weak);
        g.add_nodes(&leaves).unwrap();
        g.add_node("hub").unwrap();
        for leaf in &leaves {
            g.add_edge("hub", leaf, 1).unwrap();
        }
        let index =
            Components::build_with(&g.commit("star"), opts(UpdatePolicy::Dynamic, weak)).unwrap();
        g.remove_node("hub").unwrap();
        let target = g.commit("no hub");
        let moved = index.at(&target).unwrap();
        let fresh = Components::build_with(&target, opts(UpdatePolicy::Dynamic, weak)).unwrap();
        let s = moved.stats();
        assert_eq!(s.mode, UpdateMode::Rebuild, "weak {weak}");
        let reason = s.reason.as_deref().unwrap_or("");
        assert_eq!(reason, "node \"hub\" with incident edges removed");
        assert_eq!(
            (s.find_steps, s.scanned_edges),
            (1, fresh.stats().scanned_edges)
        );
        assert_eq!(moved.components(), fresh.components());
    }
    // A node whose only edge is a self-loop is isolated: removing it stays incremental.
    let mut g = Graph::undirected();
    g.add_nodes(["x", "y"]).unwrap();
    g.add_edge("x", "x", 1).unwrap();
    let index =
        Components::build_with(&g.commit("loop"), opts(UpdatePolicy::Dynamic, false)).unwrap();
    g.remove_node("x").unwrap();
    let moved = index.at(&g.commit("no x")).unwrap();
    let s = moved.stats();
    assert_eq!((s.mode, s.removed_nodes), (UpdateMode::Incremental, 1));
    assert_eq!((s.find_steps, s.scanned_edges), (0, 0));
    assert_eq!(moved.component_count(), 1);
}

//! Dynamic update policy and reverse (single-target) shortest paths, checked against
//! Bellman-Ford on plain maps (`tests/common`).

mod common;

use chronograph_core::{
    Direction, Error, Graph, ShortestPaths, Snapshot, SsspOptions, UpdateMode, UpdatePolicy,
};
use common::{Model, Rng, assert_witness};

fn opts(policy: UpdatePolicy, direction: Direction) -> SsspOptions {
    SsspOptions::new()
        .with_policy(policy)
        .with_direction(direction)
}

fn tokyo() -> (Snapshot, Model) {
    let mut m = Model::new(true);
    for n in ["Tokyo", "Nagoya", "Osaka", "Fukuoka"] {
        m.nodes.insert(n.into());
    }
    for (u, v, w) in [
        ("Tokyo", "Nagoya", 3),
        ("Nagoya", "Osaka", 2),
        ("Tokyo", "Osaka", 9),
        ("Osaka", "Fukuoka", 4),
    ] {
        m.edges.insert((u.into(), v.into()), w);
    }
    (m.build().commit("baseline"), m)
}

/// Checks every distance and witness of `idx` against the model, plus the bulk exports.
fn check(m: &Model, idx: &ShortestPaths, root: &str) {
    let reverse = idx.direction() == Direction::Reverse;
    let expected = if reverse {
        m.distances_to(root)
    } else {
        m.distances(root)
    };
    let mut reachable = Vec::new();
    for (node, want) in &expected {
        let got = idx.distance_to(node).unwrap();
        assert_eq!(got, *want, "distance of {node:?} (reverse {reverse})");
        match want {
            None => assert!(idx.path_to(node).unwrap().is_none()),
            Some(d) => {
                let path = idx.path_to(node).unwrap().unwrap();
                if reverse {
                    assert_witness(m, node, root, &path, *d);
                } else {
                    assert_witness(m, root, node, &path, *d);
                }
                reachable.push((node.clone(), *d));
            }
        }
    }
    let exported: Vec<(String, u128)> = idx
        .distances()
        .into_iter()
        .map(|(n, d)| (n.to_string(), d))
        .collect();
    assert_eq!(exported, reachable, "distances() export");
    assert_eq!(idx.reachable_count(), reachable.len());
    let tree = idx.tree();
    assert_eq!(tree.len(), reachable.len().saturating_sub(1));
    for (node, pred) in tree {
        let (tail, head) = if reverse {
            (&*node, &*pred)
        } else {
            (&*pred, &*node)
        };
        let w = m.weight(tail, head).expect("tree arc exists") as u128;
        let (dn, dp) = (expected[&*node].unwrap(), expected[&*pred].unwrap());
        assert_eq!(dn, dp + w, "tree arc ({tail:?}, {head:?}) must be tight");
    }
}

#[test]
fn dynamic_policy_repairs_a_closure_incrementally() {
    let (base, mut m) = tokyo();
    let paths = ShortestPaths::build_with(
        &base,
        "Tokyo",
        opts(UpdatePolicy::Dynamic, Direction::Forward),
    )
    .unwrap();
    assert_eq!(paths.policy(), UpdatePolicy::Dynamic);
    let mut outage = base.branch();
    outage.remove_edge("Nagoya", "Osaka").unwrap();
    let slow = paths.at(&outage.commit("closure")).unwrap();
    m.edges.remove(&("Nagoya".into(), "Osaka".into()));
    check(&m, &slow, "Tokyo");
    assert_eq!(slow.distance_to("Fukuoka").unwrap(), Some(13));
    assert_eq!(slow.policy(), UpdatePolicy::Dynamic, "policy is inherited");
    let s = slow.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert_eq!(s.reason, None);
    assert_eq!((s.version_steps, s.changed_edges), (1, 1));
    // Osaka and Fukuoka depended on the closed arc; Osaka restarts from Tokyo -> Osaka (9).
    assert_eq!(s.invalidated_labels, 2);
    assert_eq!(s.changed_labels, 2);
    // Subtree scan 1 (Osaka -> Fukuoka), re-seeding 2 (into Osaka, into Fukuoka), settling 1.
    assert_eq!(s.scanned_edges, 4);
    assert_eq!(s.successful_relaxations, 2);
    assert_eq!((s.heap_pushes, s.heap_pops), (2, 2));
    assert_eq!(s.seed_checks, 0);
    assert_eq!(s.copied_blocks, 2);
    assert!(!s.densified);
    // The default policy still rebuilds (0.1 contract).
    let conservative = paths
        .with_policy(UpdatePolicy::Conservative)
        .at(slow.snapshot())
        .unwrap();
    assert_eq!(conservative.mode(), UpdateMode::Rebuild);
    assert_eq!(
        conservative.distances(),
        slow.distances(),
        "both policies are exact"
    );
    assert_eq!(paths.diff(&slow).unwrap().len(), 2);
}

#[test]
fn raising_a_non_tree_arc_changes_nothing() {
    let (base, mut m) = tokyo();
    let paths = ShortestPaths::build_with(
        &base,
        "Tokyo",
        opts(UpdatePolicy::Dynamic, Direction::Forward),
    )
    .unwrap();
    let mut g = base.branch();
    g.set_weight("Tokyo", "Osaka", 12).unwrap();
    let next = paths.at(&g.commit("pricier detour")).unwrap();
    m.edges.insert(("Tokyo".into(), "Osaka".into()), 12);
    check(&m, &next, "Tokyo");
    let s = next.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert_eq!(
        (s.invalidated_labels, s.changed_labels, s.copied_blocks),
        (0, 0, 0)
    );
    let shared = next.label_sharing(&paths);
    assert_eq!(
        shared.leaves, shared.shared_leaves,
        "untouched labels stay shared"
    );
}

#[test]
fn large_affected_regions_rebuild_with_a_reason() {
    let (base, mut m) = tokyo();
    let paths = ShortestPaths::build_with(
        &base,
        "Tokyo",
        opts(UpdatePolicy::Dynamic, Direction::Forward),
    )
    .unwrap();
    let mut g = base.branch();
    g.remove_node("Nagoya").unwrap();
    let next = paths.at(&g.commit("Nagoya gone")).unwrap();
    m.nodes.remove("Nagoya");
    m.edges.retain(|(u, v), _| u != "Nagoya" && v != "Nagoya");
    check(&m, &next, "Tokyo");
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    let reason = next.stats().reason.clone().unwrap();
    assert!(reason.contains("more than half"), "{reason}");
    assert!(matches!(
        next.distance_to("Nagoya"),
        Err(Error::NodeNotFound(_))
    ));
}

#[test]
fn removing_the_root_is_an_error_under_every_policy() {
    let (base, _) = tokyo();
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        for direction in [Direction::Forward, Direction::Reverse] {
            let paths = ShortestPaths::build_with(&base, "Osaka", opts(policy, direction)).unwrap();
            let mut g = base.branch();
            g.remove_node("Osaka").unwrap();
            let err = paths.at(&g.commit("")).unwrap_err();
            assert!(matches!(err, Error::SourceMissing(_)), "{err:?}");
        }
    }
}

#[test]
fn reverse_direction_gives_distances_to_the_root() {
    let (base, m) = tokyo();
    let to_fukuoka = ShortestPaths::build_with(
        &base,
        "Fukuoka",
        opts(UpdatePolicy::Conservative, Direction::Reverse),
    )
    .unwrap();
    check(&m, &to_fukuoka, "Fukuoka");
    assert_eq!(to_fukuoka.distance_to("Tokyo").unwrap(), Some(9));
    assert_eq!(
        to_fukuoka
            .path_to("Tokyo")
            .unwrap()
            .unwrap()
            .iter()
            .map(|s| &**s)
            .collect::<Vec<_>>(),
        ["Tokyo", "Nagoya", "Osaka", "Fukuoka"],
        "reverse witnesses are in travel order"
    );
    assert_eq!(to_fukuoka.path_to("Fukuoka").unwrap().unwrap().len(), 1);
    // A new arc into the root improves only the tail.
    let mut g = base.branch();
    g.add_edge("Tokyo", "Fukuoka", 6).unwrap();
    let next = to_fukuoka.at(&g.commit("express")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
    assert_eq!(next.distance_to("Tokyo").unwrap(), Some(6));
    assert_eq!(next.distance_to("Nagoya").unwrap(), Some(6));
    // Forward and reverse indexes cannot be compared.
    let forward = ShortestPaths::build(&base, "Fukuoka").unwrap();
    assert!(matches!(
        forward.diff(&to_fukuoka),
        Err(Error::DirectionMismatch)
    ));
}

#[test]
fn reverse_equals_forward_on_undirected_graphs() {
    let mut rng = Rng::new(31);
    let m = common::random_model(&mut rng, false, 30, 70, 6);
    let snap = m.build().commit("");
    let f = ShortestPaths::build(&snap, "v000").unwrap();
    let r = ShortestPaths::build_with(
        &snap,
        "v000",
        opts(UpdatePolicy::Conservative, Direction::Reverse),
    )
    .unwrap();
    assert_eq!(f.distances(), r.distances());
    check(&m, &r, "v000");
}

#[test]
fn unreachable_regions_and_disconnection() {
    // a -> b -> c -> d, plus an isolated island e -> f.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "d", "e", "f"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "d", 1), ("e", "f", 1)])
        .unwrap();
    let base = g.commit("");
    let p = ShortestPaths::build_with(&base, "a", opts(UpdatePolicy::Dynamic, Direction::Forward))
        .unwrap();
    let mut cut = base.branch();
    cut.remove_edge("c", "d").unwrap();
    let q = p.at(&cut.commit("cut")).unwrap();
    assert_eq!(q.mode(), UpdateMode::Incremental);
    assert_eq!(q.distance_to("d").unwrap(), None);
    assert_eq!(q.stats().invalidated_labels, 1);
    // Reconnect through the island in one commit: insertions and a removal together.
    let mut w = q.snapshot().branch();
    w.add_edge("b", "e", 0).unwrap();
    w.add_edge("f", "d", 0).unwrap();
    w.remove_edge("a", "b").unwrap();
    w.add_edge("a", "b", 2).unwrap();
    let r = q.at(&w.commit("detour")).unwrap();
    assert_eq!(r.distance_to("d").unwrap(), Some(3));
    assert_eq!(r.path_to("d").unwrap().unwrap().len(), 5, "a, b, e, f, d");
}

/// One random edit on `w`/`m`, never removing `root`. Returns a short description.
fn random_edit(rng: &mut Rng, w: &mut Graph, m: &mut Model, root: &str, pool: &[String]) -> String {
    let nodes: Vec<String> = m.nodes.iter().cloned().collect();
    loop {
        match rng.below(10) {
            0 => {
                let n = rng.pick(pool).clone();
                if !m.nodes.contains(&n) {
                    w.add_node(&n).unwrap();
                    m.nodes.insert(n.clone());
                    return format!("add_node {n}");
                }
            }
            1 => {
                let n = rng.pick(&nodes).clone();
                if n != root {
                    w.remove_node(&n).unwrap();
                    m.nodes.remove(&n);
                    m.edges.retain(|(u, v), _| *u != n && *v != n);
                    return format!("remove_node {n}");
                }
            }
            2 | 3 => {
                let keys: Vec<(String, String)> = m.edges.keys().cloned().collect();
                if !keys.is_empty() {
                    let (u, v) = rng.pick(&keys).clone();
                    w.remove_edge(&u, &v).unwrap();
                    m.edges.remove(&(u.clone(), v.clone()));
                    return format!("remove_edge {u} {v}");
                }
            }
            4..=6 => {
                let keys: Vec<(String, String)> = m.edges.keys().cloned().collect();
                if !keys.is_empty() {
                    let (u, v) = rng.pick(&keys).clone();
                    let wt = rng.below(6);
                    w.set_weight(&u, &v, wt).unwrap();
                    m.edges.insert((u.clone(), v.clone()), wt);
                    return format!("set_weight {u} {v} {wt}");
                }
            }
            _ => {
                let (u, v) = (rng.pick(&nodes).clone(), rng.pick(&nodes).clone());
                let key = m.key(&u, &v);
                if let std::collections::btree_map::Entry::Vacant(slot) = m.edges.entry(key) {
                    let wt = rng.below(6);
                    w.add_edge(&u, &v, wt).unwrap();
                    slot.insert(wt);
                    return format!("add_edge {u} {v} {wt}");
                }
            }
        }
    }
}

#[test]
fn random_version_trees_match_bellman_ford_for_every_policy_and_direction() {
    let configs = [
        (UpdatePolicy::Conservative, Direction::Forward),
        (UpdatePolicy::Dynamic, Direction::Forward),
        (UpdatePolicy::Conservative, Direction::Reverse),
        (UpdatePolicy::Dynamic, Direction::Reverse),
    ];
    let pool: Vec<String> = (0..16).map(|i| format!("v{i:03}")).collect();
    let mut dynamic_incremental = 0;
    let mut dynamic_repairs = 0;
    for directed in [true, false] {
        let mut rng = Rng::new(if directed { 101 } else { 202 });
        let mut m = common::random_model(&mut rng, directed, 12, 26, 5);
        let root = "v000";
        let snap = m.build().commit("root");
        let first: Vec<ShortestPaths> = configs
            .iter()
            .map(|&(p, d)| ShortestPaths::build_with(&snap, root, opts(p, d)).unwrap())
            .collect();
        let mut history = vec![(snap, m.clone(), first)];
        for step in 0..260 {
            let (parent, pm, prior) = history[rng.below(history.len() as u64) as usize].clone();
            m = pm;
            let mut w = parent.branch();
            let mut log = Vec::new();
            for _ in 0..1 + rng.below(3) {
                log.push(random_edit(&mut rng, &mut w, &mut m, root, &pool));
            }
            let v = w.commit(&format!("step {step}"));
            let mut next = Vec::new();
            for (idx, &(policy, direction)) in prior.iter().zip(&configs) {
                let a = idx.at(&v).unwrap();
                check(&m, &a, root);
                // Same schedule, same witnesses.
                let b = idx.at(&v).unwrap();
                for n in &m.nodes {
                    assert_eq!(a.path_to(n).unwrap(), b.path_to(n).unwrap(), "{log:?}");
                }
                if policy == UpdatePolicy::Dynamic {
                    if a.mode() == UpdateMode::Incremental {
                        dynamic_incremental += 1;
                        if a.stats().invalidated_labels > 0 {
                            dynamic_repairs += 1;
                        }
                    } else {
                        let reason = a.stats().reason.clone().unwrap();
                        assert!(reason.contains("more than half"), "{reason} {log:?}");
                    }
                }
                assert_eq!((a.policy(), a.direction()), (policy, direction));
                next.push(a);
            }
            history.push((v, m.clone(), next));
        }
    }
    // The campaign must actually exercise repairs, not only rebuilds.
    assert!(dynamic_incremental > 300, "{dynamic_incremental}");
    assert!(dynamic_repairs > 100, "{dynamic_repairs}");
}

#[test]
fn long_chains_of_dynamic_updates_stay_exact() {
    // Repeatedly close and reopen arcs on a grid, always advancing from the latest index.
    let mut m = Model::new(true);
    let id = |r: usize, c: usize| format!("r{r:02}c{c:02}");
    for r in 0..12 {
        for c in 0..12 {
            m.nodes.insert(id(r, c));
            if c + 1 < 12 {
                m.edges
                    .insert((id(r, c), id(r, c + 1)), 1 + ((r * c) % 3) as u64);
            }
            if r + 1 < 12 {
                m.edges
                    .insert((id(r, c), id(r + 1, c)), 1 + ((r + c) % 4) as u64);
            }
        }
    }
    let mut snap = m.build().commit("grid");
    let mut idx = ShortestPaths::build_with(
        &snap,
        &id(0, 0),
        opts(UpdatePolicy::Dynamic, Direction::Forward),
    )
    .unwrap();
    let mut rng = Rng::new(9);
    let mut closed: Vec<((String, String), u64)> = Vec::new();
    for step in 0..200 {
        let mut w = snap.branch();
        if !closed.is_empty() && rng.below(2) == 0 {
            let i = rng.below(closed.len() as u64) as usize;
            let ((u, v), wt) = closed.swap_remove(i);
            w.add_edge(&u, &v, wt).unwrap();
            m.edges.insert((u, v), wt);
        } else {
            let keys: Vec<(String, String)> = m.edges.keys().cloned().collect();
            let key = rng.pick(&keys).clone();
            let wt = m.edges.remove(&key).unwrap();
            w.remove_edge(&key.0, &key.1).unwrap();
            closed.push((key, wt));
        }
        snap = w.commit(&format!("step {step}"));
        idx = idx.at(&snap).unwrap();
        check(&m, &idx, &id(0, 0));
    }
}

#[test]
fn the_affected_region_is_walked_breadth_first() {
    // Three of the four reachable nodes hang below s -> a, more than half. The list of a shows it:
    // that of c, which holds a loop, is not read.
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b", "c"]).unwrap();
    g.add_edges([("s", "a", 1), ("a", "b", 1), ("a", "c", 1), ("c", "c", 1)])
        .unwrap();
    let options = opts(UpdatePolicy::Dynamic, Direction::Forward);
    let index = ShortestPaths::build_with(&g.commit(""), "s", options).unwrap();
    g.remove_edge("s", "a").unwrap();
    let target = g.commit("cut");
    let moved = index.at(&target).unwrap();
    let fresh = ShortestPaths::build(&target, "s").unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert_eq!(moved.stats().scanned_edges - fresh.stats().scanned_edges, 2);
    assert_eq!(moved.distances(), fresh.distances());
}

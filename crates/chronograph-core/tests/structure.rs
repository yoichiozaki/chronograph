//! Strongly connected components, topological order and minimum spanning forests against
//! independent oracles on plain maps (`tests/common`).

mod common;

use std::collections::{BTreeMap, BTreeSet};

use chronograph_core::algorithms::{all_pairs_lowest_common_ancestor, lowest_common_ancestor};
use chronograph_core::{
    Error, Graph, Snapshot, minimum_spanning_forest, strongly_connected_components,
    topological_sort,
};
use common::{Model, Rng, random_model};

/// Nodes reachable from `s` (including `s`) following arcs.
fn reach(m: &Model, s: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::from([s.to_string()]);
    let mut stack = vec![s.to_string()];
    while let Some(x) = stack.pop() {
        for (y, _) in m.out_sorted(&x) {
            if seen.insert(y.clone()) {
                stack.push(y);
            }
        }
    }
    seen
}

fn ids(v: &[std::sync::Arc<str>]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn sccs_match_mutual_reachability() {
    let mut rng = Rng::new(3);
    for round in 0..120 {
        let directed = round % 4 != 0;
        let n = 1 + rng.below(14) as usize;
        let edges = rng.below(3 * n as u64 + 1) as usize;
        let m = random_model(&mut rng, directed, n, edges, 5);
        let snap = m.build().commit("");
        let closure: BTreeMap<String, BTreeSet<String>> =
            m.nodes.iter().map(|x| (x.clone(), reach(&m, x))).collect();
        let mut expected: Vec<Vec<String>> = Vec::new();
        let mut done = BTreeSet::new();
        for x in &m.nodes {
            if done.contains(x) {
                continue;
            }
            let comp: Vec<String> = m
                .nodes
                .iter()
                .filter(|y| closure[x].contains(*y) && closure[*y].contains(x))
                .cloned()
                .collect();
            done.extend(comp.iter().cloned());
            expected.push(comp);
        }
        expected.sort();
        let got: Vec<Vec<String>> = strongly_connected_components(&snap)
            .iter()
            .map(|c| ids(c))
            .collect();
        assert_eq!(got, expected, "round {round}");
    }
}

#[test]
fn deep_scc_chains_do_not_recurse() {
    // A 200,000-node directed cycle (one SCC) followed by a 100,000-node chain (singletons).
    let mut g = Graph::directed();
    let n = 200_000;
    let names: Vec<String> = (0..n + 100_000).map(|i| format!("n{i:06}")).collect();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    let mut edges: Vec<(&str, &str, u64)> = (0..n)
        .map(|i| (names[i].as_str(), names[(i + 1) % n].as_str(), 1))
        .collect();
    edges.extend((n..n + 99_999).map(|i| (names[i].as_str(), names[i + 1].as_str(), 1)));
    g.add_edges(edges).unwrap();
    let sccs = strongly_connected_components(&g.commit(""));
    assert_eq!(sccs.len(), 1 + 100_000);
    assert_eq!(sccs[0].len(), n);
}

/// Checks that `order` is the lexicographically smallest topological order: valid, and every
/// position holds the smallest node whose predecessors are all placed.
fn assert_smallest_topological(m: &Model, order: &[String]) {
    assert_eq!(order.len(), m.nodes.len());
    let mut placed = BTreeSet::new();
    for x in order {
        let available: Vec<&String> = m
            .nodes
            .iter()
            .filter(|y| !placed.contains(*y))
            .filter(|y| {
                m.edges
                    .keys()
                    .filter(|(_, v)| v == *y)
                    .all(|(u, _)| placed.contains(u))
            })
            .collect();
        assert_eq!(Some(x), available.first().copied(), "{order:?}");
        placed.insert(x.clone());
    }
}

fn assert_cycle(m: &Model, cycle: &[String]) {
    assert!(
        cycle.len() >= 2 && cycle.first() == cycle.last(),
        "{cycle:?}"
    );
    for pair in cycle.windows(2) {
        assert!(
            m.edges.contains_key(&(pair[0].clone(), pair[1].clone())),
            "{cycle:?} uses a missing arc"
        );
    }
    let inner: BTreeSet<&String> = cycle[1..].iter().collect();
    assert_eq!(
        inner.len(),
        cycle.len() - 1,
        "cycle repeats a node: {cycle:?}"
    );
}

#[test]
fn topological_orders_are_the_smallest_or_report_a_cycle() {
    let mut rng = Rng::new(8);
    let (mut acyclic, mut cyclic) = (0, 0);
    for round in 0..300 {
        let n = 1 + rng.below(9) as usize;
        let mut m = Model::new(true);
        for i in 0..n {
            m.nodes.insert(format!("v{i:03}"));
        }
        let names: Vec<String> = m.nodes.iter().cloned().collect();
        let forward_only = round % 2 == 0;
        for _ in 0..rng.below(2 * n as u64 + 1) {
            let (a, b) = (rng.pick(&names).clone(), rng.pick(&names).clone());
            // Even rounds: arcs only from a larger to a smaller index (acyclic, and not the
            // trivially sorted direction).
            if forward_only && a <= b {
                continue;
            }
            m.edges.insert((a, b), 1);
        }
        let snap = m.build().commit("");
        match topological_sort(&snap) {
            Ok(order) => {
                acyclic += 1;
                assert_smallest_topological(&m, &ids(&order));
            }
            Err(Error::NotAcyclic { cycle }) => {
                cyclic += 1;
                assert!(!forward_only, "acyclic graph reported a cycle: {cycle:?}");
                assert_cycle(&m, &cycle);
            }
            Err(e) => panic!("{e}"),
        }
    }
    assert!(acyclic > 150 && cyclic > 50, "{acyclic} {cyclic}");
    let mut u = Graph::undirected();
    u.add_node("a").unwrap();
    assert!(matches!(
        topological_sort(&u.commit("")),
        Err(Error::RequiresDirected)
    ));
    let mut s = Graph::directed();
    s.add_node("a").unwrap();
    s.add_edge("a", "a", 0).unwrap();
    match topological_sort(&s.commit("")) {
        Err(Error::NotAcyclic { cycle }) => assert_eq!(cycle, ["a", "a"]),
        other => panic!("{other:?}"),
    }
}

/// Prim's algorithm per component: total weight of a minimum spanning forest.
fn prim_weight(m: &Model) -> u64 {
    let mut done = BTreeSet::new();
    let mut total = 0;
    for start in &m.nodes {
        if done.contains(start) {
            continue;
        }
        done.insert(start.clone());
        loop {
            let best = m
                .edges
                .iter()
                .filter(|((u, v), _)| done.contains(u) != done.contains(v))
                .min_by_key(|(_, w)| **w);
            match best {
                Some(((u, v), w)) => {
                    total += *w;
                    done.insert(u.clone());
                    done.insert(v.clone());
                }
                None => break,
            }
        }
    }
    total
}

#[test]
fn spanning_forests_are_minimal_spanning_and_unique() {
    let mut rng = Rng::new(12);
    for round in 0..200 {
        let n = 1 + rng.below(12) as usize;
        let edges = rng.below(3 * n as u64 + 1) as usize;
        let m = random_model(&mut rng, false, n, edges, 4);
        let forest = minimum_spanning_forest(&m.build().commit("")).unwrap();
        let total: u64 = forest.iter().map(|e| e.2).sum();
        assert_eq!(total, prim_weight(&m), "round {round}");
        // A forest connecting exactly the components of the graph.
        let mut f = Model::new(false);
        f.nodes = m.nodes.clone();
        for (u, v, w) in &forest {
            assert!(u <= v);
            assert_eq!(m.weight(u, v), Some(*w), "forest edge must exist");
            assert!(f.edges.insert((u.to_string(), v.to_string()), *w).is_none());
        }
        let components: BTreeSet<BTreeSet<String>> =
            m.nodes.iter().map(|x| m.component(x)).collect();
        assert_eq!(
            forest.len(),
            m.nodes.len() - components.len(),
            "acyclic and spanning"
        );
        for x in &m.nodes {
            assert_eq!(f.component(x), m.component(x));
        }
        // Insertion order does not matter.
        let mut shuffled: Vec<((String, String), u64)> =
            m.edges.iter().map(|(k, w)| (k.clone(), *w)).collect();
        rng.shuffle(&mut shuffled);
        let mut g = Graph::undirected();
        let mut nodes: Vec<&String> = m.nodes.iter().collect();
        rng.shuffle(&mut nodes);
        g.add_nodes(nodes).unwrap();
        for ((u, v), w) in &shuffled {
            g.add_edge(v, u, *w).unwrap();
        }
        assert_eq!(minimum_spanning_forest(&g.commit("")).unwrap(), forest);
    }
    let mut d = Graph::directed();
    d.add_node("a").unwrap();
    assert!(matches!(
        minimum_spanning_forest(&d.commit("")),
        Err(Error::RequiresUndirected)
    ));
}

fn node_names(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("v{i:03}")).collect()
}

/// Every ordered pair of `names`, identities included.
fn all_name_pairs(names: &[String]) -> Vec<(String, String)> {
    names
        .iter()
        .flat_map(|u| names.iter().map(move |v| (u.clone(), v.clone())))
        .collect()
}

/// The batched answers equal the single-pair answers, in input order, for the pairs that have
/// a lowest common ancestor.
fn assert_batched_matches_single(snap: &Snapshot, pairs: &[(String, String)]) {
    let refs: Vec<(&str, &str)> = pairs.iter().map(|(u, v)| (u.as_str(), v.as_str())).collect();
    let batched: Vec<((String, String), String)> = all_pairs_lowest_common_ancestor(snap, &refs)
        .unwrap()
        .into_iter()
        .map(|((u, v), c)| ((u.to_string(), v.to_string()), c.to_string()))
        .collect();
    let mut expected = Vec::new();
    for (u, v) in pairs {
        if let Some(c) = lowest_common_ancestor(snap, u, v).unwrap() {
            expected.push(((u.clone(), v.clone()), c.to_string()));
        }
    }
    assert_eq!(batched, expected);
}

#[test]
fn batched_lowest_common_ancestors_match_single_pair_queries() {
    // Edgeless graph: identities have themselves, distinct pairs have none.
    let names = node_names(24);
    let mut g = Graph::directed();
    g.add_nodes(&names).unwrap();
    assert_batched_matches_single(&g.commit(""), &all_name_pairs(&names));

    // Chain: every pair of distinct nodes has the earlier one as its lowest common ancestor.
    let mut g = Graph::directed();
    g.add_nodes(&names).unwrap();
    for w in names.windows(2) {
        g.add_edge(&w[0], &w[1], 1).unwrap();
    }
    assert_batched_matches_single(&g.commit(""), &all_name_pairs(&names));

    // Random DAGs (arcs only from lower to higher index), with shuffled, repeated and
    // identity pairs so endpoints are shared, reused and used once.
    let mut rng = Rng::new(11);
    for _ in 0..60 {
        let n = 1 + rng.below(12) as usize;
        let names = node_names(n);
        let mut g = Graph::directed();
        g.add_nodes(&names).unwrap();
        for i in 0..n {
            for j in i + 1..n {
                if rng.below(3) == 0 {
                    g.add_edge(&names[i], &names[j], 1).unwrap();
                }
            }
        }
        let snap = g.commit("");
        let mut pairs = all_name_pairs(&names);
        rng.shuffle(&mut pairs);
        let repeats: Vec<(String, String)> = pairs.iter().take(n).cloned().collect();
        pairs.extend(repeats);
        assert_batched_matches_single(&snap, &pairs);
    }

    // An unknown ID fails the whole batch.
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let snap = g.commit("");
    assert!(all_pairs_lowest_common_ancestor(&snap, &[("a", "a"), ("a", "missing")]).is_err());
}

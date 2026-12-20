//! Bridges, articulation points and dominator trees against their definitions on a map model:
//! deleting an edge or a node and recounting components, or deleting a candidate dominator and
//! retesting reachability.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use chronograph_core::{Error, Graph, articulation_points, bridges, dominator_tree};
use common::{Model, Rng, random_model};

/// Number of connected components of the undirected model.
fn component_count(m: &Model) -> usize {
    let mut seen = BTreeSet::new();
    let mut count = 0;
    for n in &m.nodes {
        if seen.contains(n) {
            continue;
        }
        count += 1;
        seen.extend(m.component(n));
    }
    count
}

fn without_node(m: &Model, n: &str) -> Model {
    let mut out = m.clone();
    out.nodes.remove(n);
    out.edges.retain(|(u, v), _| u != n && v != n);
    out
}

fn expected_bridges(m: &Model) -> Vec<(String, String)> {
    let base = component_count(m);
    let mut out = Vec::new();
    for (u, v) in m.edges.keys() {
        if u == v {
            continue;
        }
        let mut cut = m.clone();
        cut.edges.remove(&(u.clone(), v.clone()));
        if component_count(&cut) > base {
            out.push((u.clone(), v.clone()));
        }
    }
    out
}

fn expected_points(m: &Model) -> Vec<String> {
    let base = component_count(m);
    m.nodes
        .iter()
        .filter(|n| component_count(&without_node(m, n)) > base)
        .cloned()
        .collect()
}

/// Immediate dominators by definition: `d` strictly dominates `v` when `v` is unreachable
/// from the root once `d` is deleted; the immediate dominator is the strict dominator that
/// every other strict dominator also dominates (the one with the most dominators itself).
fn expected_idoms(m: &Model, root: &str) -> Vec<(String, String)> {
    let reachable = m.reachable(root);
    let mut strict: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for v in &reachable {
        if v == root {
            continue;
        }
        let mut ds = BTreeSet::from([root.to_string()]);
        for d in &reachable {
            if d != root && d != v && !without_node(m, d).reachable(root).contains(v) {
                ds.insert(d.clone());
            }
        }
        strict.insert(v.clone(), ds);
    }
    let depth = |d: &String| strict.get(d).map_or(0, BTreeSet::len);
    strict
        .iter()
        .map(|(v, ds)| {
            (
                v.clone(),
                ds.iter().max_by_key(|d| depth(d)).unwrap().clone(),
            )
        })
        .collect()
}

fn pairs(found: Vec<(std::sync::Arc<str>, std::sync::Arc<str>)>) -> Vec<(String, String)> {
    found
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn bridges_and_articulation_points_match_their_definitions() {
    for seed in 0..150u64 {
        let mut rng = Rng::new(0xB41D + seed);
        let n = 3 + rng.below(12) as usize;
        let m = rng.below(2 * n as u64) as usize;
        let model = random_model(&mut rng, false, n, m, 3);
        let snap = model.build().commit("");
        assert_eq!(
            pairs(bridges(&snap).unwrap()),
            expected_bridges(&model),
            "seed {seed}"
        );
        let points: Vec<String> = articulation_points(&snap)
            .unwrap()
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(points, expected_points(&model), "seed {seed}");
    }
}

#[test]
fn dominator_trees_match_the_definition_on_directed_and_undirected_graphs() {
    for directed in [true, false] {
        for seed in 0..150u64 {
            let mut rng = Rng::new(0xD011 + seed);
            let n = 2 + rng.below(12) as usize;
            let m = rng.below(3 * n as u64) as usize;
            let model = random_model(&mut rng, directed, n, m, 3);
            let snap = model.build().commit("");
            let root = model.nodes.iter().next().unwrap().clone();
            assert_eq!(
                pairs(dominator_tree(&snap, &root).unwrap()),
                expected_idoms(&model, &root),
                "directed {directed} seed {seed}"
            );
        }
    }
}

#[test]
fn examples_and_errors() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d", "e"]).unwrap();
    g.add_edges([
        ("a", "b", 1),
        ("b", "c", 1),
        ("c", "a", 1),
        ("c", "d", 1),
        ("d", "e", 1),
        ("e", "e", 1),
    ])
    .unwrap();
    let snap = g.commit("");
    assert_eq!(
        pairs(bridges(&snap).unwrap()),
        [("c", "d"), ("d", "e")].map(|(a, b)| (a.to_string(), b.to_string()))
    );
    let points: Vec<String> = articulation_points(&snap)
        .unwrap()
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(points, ["c", "d"]);
    let mut d = Graph::directed();
    d.add_nodes(["r", "x"]).unwrap();
    let dsnap = d.commit("");
    assert_eq!(bridges(&dsnap).unwrap_err(), Error::RequiresUndirected);
    assert_eq!(
        articulation_points(&dsnap).unwrap_err(),
        Error::RequiresUndirected
    );
    assert!(dominator_tree(&dsnap, "r").unwrap().is_empty());
    assert!(matches!(
        dominator_tree(&dsnap, "zz").unwrap_err(),
        Error::NodeNotFound(_)
    ));
    // A long chain exercises deep path compression without recursion.
    let mut chain = Graph::directed();
    let ids: Vec<String> = (0..100_000).map(|i| format!("v{i:06}")).collect();
    chain.add_nodes(ids.iter().map(String::as_str)).unwrap();
    chain
        .add_edges(ids.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
        .unwrap();
    let tree = dominator_tree(&chain.commit(""), &ids[0]).unwrap();
    assert_eq!(tree.len(), 99_999);
    assert_eq!(&*tree[99_998].1, ids[99_998].as_str());
    let undirected_chain: Vec<(String, String)> = {
        let mut u = Graph::undirected();
        u.add_nodes(ids.iter().map(String::as_str)).unwrap();
        u.add_edges(ids.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
            .unwrap();
        pairs(bridges(&u.commit("")).unwrap())
    };
    assert_eq!(undirected_chain.len(), 99_999);
}

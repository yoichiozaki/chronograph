//! Change-set algebra (inverse, composition), content-based diffs across lineages, content
//! digests and per-element histories, checked on random version trees against the model.

mod common;

use std::collections::BTreeMap;

use chronograph_core::{Error, Graph, GraphDiff, Snapshot, VersionId, diff, diff_by_content};
use common::{Model, Rng, model_content};

/// A random version tree: every snapshot with the model of its content.
fn random_tree(rng: &mut Rng, directed: bool, steps: usize) -> Vec<(Snapshot, Model)> {
    let mut model = common::random_model(rng, directed, 6, 8, 5);
    let base = model.build().commit("base");
    let mut versions = vec![(base, model.clone())];
    for step in 0..steps {
        let pick = rng.below(versions.len() as u64) as usize;
        let (parent, parent_model) = versions[pick].clone();
        model = parent_model;
        let mut g = parent.branch();
        for _ in 0..1 + rng.below(4) {
            let names: Vec<String> = model.nodes.iter().cloned().collect();
            match rng.below(6) {
                0 => {
                    let id = format!("n{step}");
                    if model.nodes.insert(id.clone()) {
                        g.add_node(&id).unwrap();
                    }
                }
                1 if names.len() > 1 => {
                    let id = rng.pick(&names).clone();
                    g.remove_node(&id).unwrap();
                    model.nodes.remove(&id);
                    model.edges.retain(|(u, v), _| *u != id && *v != id);
                }
                2 if !model.edges.is_empty() => {
                    let keys: Vec<(String, String)> = model.edges.keys().cloned().collect();
                    let (u, v) = rng.pick(&keys).clone();
                    let w = rng.below(6);
                    g.set_weight(&u, &v, w).unwrap();
                    model.edges.insert((u, v), w);
                }
                3 if !model.edges.is_empty() => {
                    let keys: Vec<(String, String)> = model.edges.keys().cloned().collect();
                    let (u, v) = rng.pick(&keys).clone();
                    g.remove_edge(&u, &v).unwrap();
                    model.edges.remove(&(u, v));
                }
                _ if !names.is_empty() => {
                    let (u, v) = (rng.pick(&names).clone(), rng.pick(&names).clone());
                    let k = model.key(&u, &v);
                    if let std::collections::btree_map::Entry::Vacant(e) = model.edges.entry(k) {
                        let w = rng.below(6);
                        g.add_edge(&u, &v, w).unwrap();
                        e.insert(w);
                    }
                }
                _ => {}
            }
        }
        versions.push((g.commit(&format!("step {step}")), model.clone()));
    }
    versions
}

#[test]
fn composition_and_inversion_agree_with_direct_diffs() {
    for directed in [true, false] {
        for seed in 0..40u64 {
            let mut rng = Rng::new(0xD1FF + seed);
            let tree = random_tree(&mut rng, directed, 20);
            for _ in 0..30 {
                let pick = |rng: &mut Rng| &tree[rng.below(tree.len() as u64) as usize].0;
                let (a, b, c) = (pick(&mut rng), pick(&mut rng), pick(&mut rng));
                let (ab, bc, ac) = (
                    diff(a, b).unwrap(),
                    diff(b, c).unwrap(),
                    diff(a, c).unwrap(),
                );
                assert_eq!(ab.inverse(), diff(b, a).unwrap());
                assert_eq!(ab.then(&bc, directed).unwrap(), ac, "seed {seed}");
                assert!(ab.then(&ab.inverse(), directed).unwrap().is_empty());
                assert_eq!(ab.inverse().inverse(), ab);
                // Composition is associative.
                let cd = diff(c, pick(&mut rng)).unwrap();
                let left = ab.then(&bc, directed).unwrap().then(&cd, directed).unwrap();
                let right = ab.then(&bc.then(&cd, directed).unwrap(), directed).unwrap();
                assert_eq!(left, right, "seed {seed}");
                // The composed change set turns `a` into `c`.
                let mut w = a.branch();
                w.apply_diff(&ac).unwrap();
                assert_eq!(common::content(&w.commit("")), common::content(c));
            }
        }
    }
}

#[test]
fn incompatible_or_malformed_change_sets_are_rejected() {
    let a: std::sync::Arc<str> = "a".into();
    let b: std::sync::Arc<str> = "b".into();
    let add_a = GraphDiff {
        added_nodes: vec![a.clone()],
        ..Default::default()
    };
    let err = add_a.then(&add_a, true).unwrap_err();
    assert!(matches!(err, Error::IncompatibleDiffs(_)), "{err}");
    assert!(err.to_string().contains("adds node \"a\""), "{err}");
    let link = GraphDiff {
        added_edges: vec![(a.clone(), b.clone(), 3)],
        ..Default::default()
    };
    let reweight = GraphDiff {
        weight_changes: vec![(b.clone(), a.clone(), 4, 5)],
        ..Default::default()
    };
    // Undirected: (b, a) is the edge added with weight 3, not 4.
    let err = link.then(&reweight, false).unwrap_err();
    assert!(err.to_string().contains("weight 3"), "{err}");
    // Directed: (b, a) is another edge, so the reweight is a separate key.
    assert_eq!(link.then(&reweight, true).unwrap().len(), 2);
    let twice = GraphDiff {
        added_edges: vec![(a.clone(), b.clone(), 1), (b.clone(), a.clone(), 1)],
        ..Default::default()
    };
    assert!(matches!(
        twice.then(&GraphDiff::default(), false),
        Err(Error::IncompatibleDiffs(_))
    ));
    assert!(twice.then(&GraphDiff::default(), true).is_ok());
    let both = GraphDiff {
        added_nodes: vec![a.clone()],
        removed_nodes: vec![a.clone()],
        ..Default::default()
    };
    assert!(matches!(
        both.then(&GraphDiff::default(), true),
        Err(Error::IncompatibleDiffs(_))
    ));
}

#[test]
fn content_diffs_work_across_lineages_and_match_lineage_diffs() {
    for directed in [true, false] {
        for seed in 0..30u64 {
            let mut rng = Rng::new(0xC0DE + seed);
            let tree = random_tree(&mut rng, directed, 15);
            for _ in 0..20 {
                let (a, _) = &tree[rng.below(tree.len() as u64) as usize];
                let (b, _) = &tree[rng.below(tree.len() as u64) as usize];
                assert_eq!(diff_by_content(a, b).unwrap(), diff(a, b).unwrap());
                let copy = Snapshot::from_bytes(&a.to_bytes()).unwrap();
                assert!(!copy.same_lineage(a));
                assert_eq!(diff_by_content(&copy, b).unwrap(), diff(a, b).unwrap());
                assert!(diff_by_content(&copy, a).unwrap().is_empty());
            }
        }
    }
    let d = Graph::directed().commit("");
    let u = Graph::undirected().commit("");
    assert_eq!(
        diff_by_content(&d, &u).unwrap_err(),
        Error::DirectednessMismatch
    );
}

#[test]
fn content_digests_identify_content_not_history() {
    for directed in [true, false] {
        let mut rng = Rng::new(0xD16E + u64::from(directed));
        let tree = random_tree(&mut rng, directed, 40);
        let mut by_content: BTreeMap<String, String> = BTreeMap::new();
        for (snap, model) in &tree {
            let key = format!("{:?}", model_content(model));
            let digest = snap.content_digest_hex();
            assert_eq!(digest.len(), 64);
            assert_eq!(digest, snap.content_digest_hex(), "cached value is stable");
            match by_content.get(&key) {
                Some(seen) => assert_eq!(seen, &digest, "equal content, different digest"),
                None => {
                    assert!(
                        !by_content.values().any(|d| d == &digest),
                        "different content, same digest"
                    );
                    by_content.insert(key, digest.clone());
                }
            }
            // Messages, lineages and insertion order do not matter.
            let mut g = Graph::new(directed);
            for n in model.nodes.iter().rev() {
                g.add_node(n).unwrap();
            }
            for ((u, v), w) in model.edges.iter().rev() {
                g.add_edge(u, v, *w).unwrap();
            }
            assert_eq!(g.commit("another message").content_digest_hex(), digest);
        }
    }
    // Directedness is part of the content.
    assert_ne!(
        Graph::directed().commit("").content_digest(),
        Graph::undirected().commit("").content_digest()
    );
}

#[test]
fn element_histories_list_every_change_on_the_ancestry() {
    for directed in [true, false] {
        for seed in 0..20u64 {
            let mut rng = Rng::new(0x415 + seed);
            let tree = random_tree(&mut rng, directed, 25);
            let (leaf, _) = tree.last().unwrap();
            // Replay the ancestry with the model to find the expected events.
            let ids: Vec<VersionId> = leaf.history().iter().map(|(id, _)| *id).collect();
            let by_id: BTreeMap<VersionId, &Model> =
                tree.iter().map(|(s, m)| (s.version_id(), m)).collect();
            let mut names: Vec<String> = tree
                .iter()
                .flat_map(|(_, m)| m.nodes.iter().cloned())
                .collect();
            names.sort();
            names.dedup();
            names.push("never".to_string());
            let root_model = by_id[&ids[0]];
            for n in &names {
                let mut expected = Vec::new();
                if root_model.nodes.contains(n) {
                    expected.push((ids[0], false, true));
                }
                for pair in ids.windows(2) {
                    let (before, after) = (by_id.get(&pair[0]), by_id.get(&pair[1]));
                    let (Some(before), Some(after)) = (before, after) else {
                        continue;
                    };
                    let (was, is) = (before.nodes.contains(n), after.nodes.contains(n));
                    if was != is {
                        expected.push((pair[1], was, is));
                    }
                }
                let got: Vec<(VersionId, bool, bool)> = leaf.node_history(n);
                assert_eq!(got, expected, "node {n} seed {seed}");
            }
            for u in &names {
                for v in &names {
                    let mut expected = Vec::new();
                    if let Some(w) = root_model.weight(u, v) {
                        expected.push((ids[0], None, Some(w)));
                    }
                    for pair in ids.windows(2) {
                        let (Some(before), Some(after)) =
                            (by_id.get(&pair[0]), by_id.get(&pair[1]))
                        else {
                            continue;
                        };
                        let (was, is) = (before.weight(u, v), after.weight(u, v));
                        if was != is {
                            expected.push((pair[1], was, is));
                        }
                    }
                    let got = leaf.edge_history(u, v);
                    assert_eq!(got, expected, "edge ({u}, {v}) seed {seed}");
                }
            }
        }
    }
}

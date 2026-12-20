//! Lineage queries (history, ancestry, common ancestors) against a plain parent map.

mod common;

use std::collections::HashMap;

use chronograph_core::{Error, Graph, Snapshot, VersionId, common_ancestor};
use common::Rng;

/// Ancestors of `v` from the root to `v` itself, following the recorded parent map.
fn chain(parents: &HashMap<VersionId, Option<VersionId>>, v: VersionId) -> Vec<VersionId> {
    let mut out = vec![v];
    let mut cur = v;
    while let Some(p) = parents[&cur] {
        out.push(p);
        cur = p;
    }
    out.reverse();
    out
}

#[test]
fn lineage_queries_match_the_recorded_tree() {
    let mut rng = Rng::new(4);
    let mut g = Graph::undirected();
    g.add_node("x").unwrap();
    let root = g.commit("root");
    let mut parents = HashMap::from([(root.version_id(), None)]);
    let mut messages = HashMap::from([(root.version_id(), "root".to_string())]);
    let mut all: Vec<Snapshot> = vec![root];
    for i in 0..200 {
        let parent = all[rng.below(all.len() as u64) as usize].clone();
        let mut w = parent.branch();
        let message = format!("commit {i}");
        let v = w.commit(&message);
        parents.insert(v.version_id(), Some(parent.version_id()));
        messages.insert(v.version_id(), message);
        assert_eq!(v.parent_id(), Some(parent.version_id()));
        all.push(v);
    }
    for _ in 0..400 {
        let a = &all[rng.below(all.len() as u64) as usize];
        let b = &all[rng.below(all.len() as u64) as usize];
        let (ca, cb) = (
            chain(&parents, a.version_id()),
            chain(&parents, b.version_id()),
        );
        let history: Vec<(VersionId, String)> = a
            .history()
            .into_iter()
            .map(|(id, m)| (id, m.to_string()))
            .collect();
        let expected: Vec<(VersionId, String)> =
            ca.iter().map(|id| (*id, messages[id].clone())).collect();
        assert_eq!(history, expected);
        assert_eq!(a.depth() as usize + 1, ca.len());
        assert_eq!(a.is_ancestor_of(b), cb.contains(&a.version_id()));
        let lca = ca
            .iter()
            .zip(&cb)
            .take_while(|(x, y)| x == y)
            .last()
            .map(|(x, _)| *x)
            .unwrap();
        assert_eq!(common_ancestor(a, b).unwrap(), lca);
        assert_eq!(common_ancestor(b, a).unwrap(), lca);
    }
    let other = Graph::undirected().commit("elsewhere");
    assert!(!all[0].is_ancestor_of(&other));
    assert!(matches!(
        common_ancestor(&all[0], &other),
        Err(Error::UnrelatedLineage)
    ));
}

#[test]
fn history_survives_dropped_branches() {
    let mut g = Graph::directed();
    let mut last = g.commit("v0");
    for i in 1..=50 {
        last = g.commit(&format!("v{i}"));
    }
    drop(g);
    let history = last.history();
    assert_eq!(history.len(), 51);
    assert_eq!(history[0].1, "v0");
    assert_eq!(history[50], (last.version_id(), "v50"));
}

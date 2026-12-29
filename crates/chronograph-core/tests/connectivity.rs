//! G4: persistent incremental connectivity.

mod common;

use chronograph_core::{Components, Error, Graph, Snapshot, UpdateMode, connectivity};
use common::{Model, Rng};

/// Every pair query must agree with traversal of the model.
fn check(c: &Components, m: &Model) {
    let nodes: Vec<&String> = m.nodes.iter().collect();
    let mut comps = 0;
    let mut seen = std::collections::BTreeSet::new();
    for a in &nodes {
        let comp = m.component(a);
        if seen.insert(comp.iter().next().unwrap().clone()) {
            comps += 1;
        }
        for b in &nodes {
            assert_eq!(c.connected(a, b).unwrap(), comp.contains(*b), "{a} ~ {b}");
        }
    }
    assert_eq!(c.component_count(), comps);
}

#[test]
fn acceptance_style_modes_and_errors() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edge("b", "a", 1).unwrap();
    let v = g.commit("");
    let c = connectivity(&v).unwrap();
    assert_eq!(c.mode(), UpdateMode::Build);
    assert_eq!(c.component_count(), 3);
    assert!(c.connected("d", "d").unwrap(), "a node connects to itself");
    assert_eq!(
        c.connected("a", "zz").unwrap_err(),
        Error::NodeNotFound("zz".into())
    );
    g.add_edge("c", "b", 1).unwrap();
    let w = g.commit("");
    let child = c.at(&w).unwrap();
    assert_eq!(child.mode(), UpdateMode::Incremental);
    assert_eq!((child.stats().unions, child.stats().scanned_edges), (1, 0));
    assert!(!c.connected("a", "c").unwrap());
    assert!(child.connected("a", "c").unwrap());
    assert_eq!(child.component_count(), 2);
    g.remove_edge("b", "a").unwrap();
    let rebuilt = child.at(&g.commit("")).unwrap();
    assert_eq!(rebuilt.mode(), UpdateMode::Rebuild);
    assert!(
        rebuilt
            .stats()
            .reason
            .as_deref()
            .unwrap()
            .contains("removed")
    );
    assert!(!rebuilt.connected("a", "c").unwrap());
    // Directed graphs are refused instead of guessing weak or strong connectivity.
    let mut d = Graph::directed();
    d.add_node("x").unwrap();
    assert_eq!(
        connectivity(&d.commit("")).unwrap_err(),
        Error::RequiresUndirected
    );
}

#[test]
fn loops_weights_isolated_nodes_and_redundant_unions() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("c", "c", 0)]).unwrap();
    let v = g.commit("");
    let c = connectivity(&v).unwrap();
    assert_eq!(c.component_count(), 2);
    g.add_edge("b", "b", 4).unwrap(); // loop: no change
    g.set_weight("a", "b", 99).unwrap(); // weights have no effect
    g.add_node("lonely").unwrap(); // isolated node: new component
    let w = g.commit("");
    let d = c.at(&w).unwrap();
    assert_eq!(d.mode(), UpdateMode::Incremental);
    assert_eq!(d.component_count(), 3);
    assert_eq!((d.stats().unions, d.stats().added_nodes), (0, 1));
    g.add_edge("a", "c", 1).unwrap();
    g.add_edge("b", "c", 1).unwrap(); // redundant once a~c
    let x = d.at(&g.commit("")).unwrap();
    assert_eq!(x.component_count(), 2);
    assert_eq!(x.stats().unions, 1);
    assert!(x.connected("lonely", "lonely").unwrap());
    assert!(!x.connected("lonely", "a").unwrap());
}

#[test]
fn randomized_histories_match_recomputed_components() {
    let mut rng = Rng::new(404);
    let names: Vec<String> = (0..12).map(|i| format!("n{i:02}")).collect();
    let mut m = Model::new(false);
    m.nodes.extend(names.iter().take(8).cloned());
    let root = m.build().commit("root");
    let mut history: Vec<(Snapshot, Model, Components)> =
        vec![(root.clone(), m, connectivity(&root).unwrap())];
    let mut modes = std::collections::HashMap::new();
    for step in 0..400 {
        let (parent, model, index) = history[rng.below(history.len() as u64) as usize].clone();
        let mut model = model;
        let mut g = parent.branch();
        for _ in 0..1 + rng.below(4) {
            let u = rng.pick(&names).clone();
            let v = rng.pick(&names).clone();
            let roll = rng.below(12);
            if roll == 0 && model.nodes.remove(&u) {
                g.remove_node(&u).unwrap();
                model.edges.retain(|(a, b), _| a != &u && b != &u);
            } else if roll == 1 && !model.nodes.contains(&u) {
                g.add_node(&u).unwrap();
                model.nodes.insert(u.clone());
            } else if roll == 2 {
                let key = model.key(&u, &v);
                if model.edges.remove(&key).is_some() {
                    g.remove_edge(&u, &v).unwrap();
                }
            } else if model.nodes.contains(&u) && model.nodes.contains(&v) {
                let key = model.key(&u, &v);
                let w = rng.below(5);
                if let std::collections::btree_map::Entry::Vacant(e) = model.edges.entry(key) {
                    g.add_edge(&u, &v, w).unwrap();
                    e.insert(w);
                } else {
                    g.set_weight(&u, &v, w).unwrap();
                    model.edges.insert(model.key(&u, &v), w);
                }
            }
        }
        let snap = g.commit(&format!("{step}"));
        let next = index.at(&snap).unwrap();
        *modes.entry(next.mode()).or_insert(0usize) += 1;
        check(&next, &model);
        let (_, om, oi) = &history[rng.below(history.len() as u64) as usize];
        check(oi, om);
        history.push((snap, model, next));
    }
    assert!(
        modes.get(&UpdateMode::Incremental).copied().unwrap_or(0) > 100,
        "{modes:?}"
    );
    assert!(
        modes.get(&UpdateMode::Rebuild).copied().unwrap_or(0) > 10,
        "{modes:?}"
    );
}

#[test]
fn long_chain_of_sibling_branches_with_different_union_outcomes() {
    // Path of siblings: each level branches twice from the previous left child; the right
    // child merges a different pair, so union outcomes diverge at every level.
    let mut m = Model::new(false);
    for i in 0..64 {
        m.nodes.insert(format!("x{i:02}"));
    }
    let root = m.build().commit("");
    let c0 = connectivity(&root).unwrap();
    let mut left_snap = root.clone();
    let mut left_index = c0.clone();
    let mut left_model = m.clone();
    let mut kept = Vec::new();
    for level in 0..60 {
        let mut l = left_snap.branch();
        let mut r = left_snap.branch();
        let (a, b) = (format!("x{level:02}"), format!("x{:02}", level + 1));
        let (c, d) = (
            format!("x{:02}", 63 - level % 3),
            format!("x{:02}", (level * 7) % 64),
        );
        l.add_edge(&a, &b, 1).unwrap();
        let mut rm = left_model.clone();
        if !rm.edges.contains_key(&rm.key(&c, &d)) {
            r.add_edge(&c, &d, 1).unwrap();
            rm.edges.insert(rm.key(&c, &d), 1);
        }
        left_model.edges.insert(left_model.key(&a, &b), 1);
        let (ls, rs) = (l.commit("l"), r.commit("r"));
        let ri = left_index.at(&rs).unwrap();
        left_index = left_index.at(&ls).unwrap();
        assert_eq!(left_index.mode(), UpdateMode::Incremental);
        check(&ri, &rm);
        kept.push((ri, rm));
        left_snap = ls;
    }
    check(&left_index, &left_model);
    assert_eq!(left_index.component_count(), 64 - 60);
    for (ri, rm) in kept.iter().step_by(7) {
        check(ri, rm);
    }
    check(&c0, &m);
}

#[test]
fn union_by_size_keeps_long_merge_chains_shallow() {
    let n = 4096usize;
    let mut g = Graph::undirected();
    g.add_nodes((0..n).map(|i| format!("p{i:04}"))).unwrap();
    let v0 = g.commit("");
    let mut idx = connectivity(&v0).unwrap();
    // Merge pairs, then pairs of pairs, ... one commit per round.
    let mut width = 1;
    while width < n {
        for i in (0..n).step_by(2 * width) {
            g.add_edge(&format!("p{i:04}"), &format!("p{:04}", i + width), 1)
                .unwrap();
        }
        idx = idx.at(&g.commit("round")).unwrap();
        assert_eq!(idx.mode(), UpdateMode::Incremental);
        width *= 2;
    }
    assert_eq!(idx.component_count(), 1);
    // Each find walks at most log2(n) = 12 links.
    let st = idx.stats();
    assert!(st.find_steps <= 2 * 12, "{st:?}");
    assert!(idx.connected("p0000", "p4095").unwrap());
}

#[test]
fn a_union_copies_the_paths_of_both_roots() {
    // 33 nodes fill one leaf of the trie and start a second one. A union writes the entries of
    // both roots: root and leaf if they share the leaf, one more block otherwise.
    let mut g = Graph::undirected();
    g.add_nodes((0..33).map(|i| i.to_string())).unwrap();
    let base = g.commit("isolated");
    let index = connectivity(&base).unwrap();
    for (v, blocks) in [("31", 2), ("32", 3)] {
        let mut w = base.branch();
        w.add_edge("0", v, 1).unwrap();
        let joined = index.at(&w.commit("joined")).unwrap();
        let s = joined.stats();
        assert_eq!((s.unions, s.copied_blocks), (1, blocks), "{v}");
        assert!(joined.connected("0", v).unwrap());
        assert_eq!(joined.component_count(), 32);
    }
}

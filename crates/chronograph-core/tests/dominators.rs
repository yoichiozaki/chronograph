//! Dominator-tree indexes maintained across versions, checked against the definition on a map
//! model (`d` dominates `v` when deleting `d` disconnects `v` from the root) and against the
//! static Lengauer–Tarjan implementation (`dominator_tree`) on every version of random branching
//! histories, under both update policies.

mod common;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use chronograph_core::{
    Dominators, Error, Graph, Snapshot, UpdateMode, UpdatePolicy, Value, dominator_tree, dominators,
};
use common::{Model, Rng};

fn pairs(found: &[(Arc<str>, Arc<str>)]) -> Vec<(String, String)> {
    found
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn without_node(m: &Model, n: &str) -> Model {
    let mut out = m.clone();
    out.nodes.remove(n);
    out.edges.retain(|(u, v), _| u != n && v != n);
    out
}

/// Dominators by definition: `d` dominates a reachable node `v` when `v` is `d` or the root, or
/// `v` is unreachable from the root once `d` is deleted.
fn dominator_sets(m: &Model, root: &str) -> BTreeMap<String, BTreeSet<String>> {
    let reachable = m.reachable(root);
    let mut sets: BTreeMap<String, BTreeSet<String>> = reachable
        .iter()
        .map(|v| (v.clone(), BTreeSet::from([root.to_string(), v.clone()])))
        .collect();
    for d in reachable.iter().filter(|d| *d != root) {
        let after = without_node(m, d).reachable(root);
        for v in reachable.iter().filter(|v| *v != d && !after.contains(*v)) {
            sets.get_mut(v).unwrap().insert(d.clone());
        }
    }
    sets
}

/// Immediate dominators from the sets: the strict dominator that is dominated by all others,
/// that is, the one with the most dominators of its own.
fn idoms_of(sets: &BTreeMap<String, BTreeSet<String>>, root: &str) -> Vec<(String, String)> {
    sets.iter()
        .filter(|(v, _)| *v != root)
        .map(|(v, ds)| {
            let idom = ds
                .iter()
                .filter(|d| *d != v)
                .max_by_key(|d| sets[*d].len())
                .unwrap();
            (v.clone(), idom.clone())
        })
        .collect()
}

/// Every query of `index` against the definition.
fn check_definition(m: &Model, root: &str, index: &Dominators, ctx: &str) {
    let sets = dominator_sets(m, root);
    let idoms = idoms_of(&sets, root);
    assert_eq!(pairs(&index.tree()), idoms, "{ctx}: tree");
    assert_eq!(index.reachable_count(), sets.len(), "{ctx}: reachable");
    let by_node: BTreeMap<&String, &String> = idoms.iter().map(|(v, d)| (v, d)).collect();
    for v in &m.nodes {
        assert_eq!(
            index.idom(v).unwrap().map(|d| d.to_string()).as_ref(),
            by_node.get(v).copied(),
            "{ctx}: idom({v})"
        );
        assert_eq!(
            index.is_reachable(v).unwrap(),
            sets.contains_key(v),
            "{ctx}"
        );
        for a in &m.nodes {
            let expected = sets.get(v).is_some_and(|ds| ds.contains(a));
            assert_eq!(
                index.dominates(a, v).unwrap(),
                expected,
                "{ctx}: dominates({a}, {v})"
            );
        }
    }
}

/// The index against the static Lengauer–Tarjan implementation on its own version.
fn check_static(snapshot: &Snapshot, root: &str, index: &Dominators, ctx: &str) {
    assert_eq!(index.version_id(), snapshot.version_id(), "{ctx}");
    assert_eq!(
        index.tree(),
        dominator_tree(snapshot, root).unwrap(),
        "{ctx}: tree"
    );
}

/// A model whose first `chain` nodes form a path from the root (so the tree has depth), plus
/// `extra` random arcs among `n` nodes.
fn random_flow_model(rng: &mut Rng, directed: bool, n: usize, chain: usize, extra: usize) -> Model {
    let mut m = Model::new(directed);
    let names: Vec<String> = (0..n).map(|i| format!("v{i:03}")).collect();
    m.nodes.extend(names.iter().cloned());
    for w in names[..chain.min(n)].windows(2) {
        m.edges.insert(m.key(&w[0], &w[1]), 1);
    }
    for _ in 0..extra {
        let (u, v) = (rng.pick(&names).clone(), rng.pick(&names).clone());
        let key = m.key(&u, &v);
        m.edges.entry(key).or_insert(1);
    }
    m
}

/// One random edit applied to both the workspace and the model: node additions and removals
/// (never the root), arc insertions (to and from unreachable nodes too), removals and
/// self-loops.
fn random_edit(rng: &mut Rng, g: &mut Graph, m: &mut Model, next_id: &mut usize, root: &str) {
    let nodes: Vec<String> = m.nodes.iter().cloned().collect();
    match rng.below(12) {
        0 => {
            let id = format!("x{next_id:03}");
            *next_id += 1;
            g.add_node(&id).unwrap();
            m.nodes.insert(id);
        }
        1 if nodes.len() > 3 => {
            let id = rng.pick(&nodes).clone();
            if id != root {
                g.remove_node(&id).unwrap();
                m.nodes.remove(&id);
                m.edges.retain(|(u, v), _| u != &id && v != &id);
            }
        }
        2..=4 if !m.edges.is_empty() => {
            let keys: Vec<(String, String)> = m.edges.keys().cloned().collect();
            let (u, v) = rng.pick(&keys).clone();
            g.remove_edge(&u, &v).unwrap();
            m.edges.remove(&(u, v));
        }
        5 => {
            let u = rng.pick(&nodes).clone();
            if let Entry::Vacant(slot) = m.edges.entry((u.clone(), u.clone())) {
                g.add_edge(&u, &u, 1).unwrap();
                slot.insert(1);
            }
        }
        _ => {
            let (u, v) = (rng.pick(&nodes).clone(), rng.pick(&nodes).clone());
            if let Entry::Vacant(slot) = m.edges.entry(m.key(&u, &v)) {
                g.add_edge(&u, &v, 1).unwrap();
                slot.insert(1);
            }
        }
    }
}

#[test]
fn random_histories_match_the_definition_under_both_policies() {
    let mut totals = [0u64; 6];
    for seed in 0..120u64 {
        let mut rng = Rng::new(0xD011_0000 + seed);
        let directed = seed % 3 != 2;
        let n = 6 + rng.below(8) as usize;
        let chain = if seed % 2 == 0 { n } else { 2 };
        let extra = rng.below(n as u64) as usize;
        let mut model = random_flow_model(&mut rng, directed, n, chain, extra);
        let root = "v000".to_string();
        let mut g = model.build();
        let base = g.commit("base");
        let mut conservative = dominators(&base, &root).unwrap();
        let mut dynamic = Dominators::build_with(&base, &root, UpdatePolicy::Dynamic).unwrap();
        check_definition(&model, &root, &conservative, &format!("seed {seed} base"));
        let mut history: Vec<(Snapshot, Model)> = vec![(base, model.clone())];
        let mut next_id = 0;
        for step in 0..20 {
            for _ in 0..1 + rng.below(3) {
                random_edit(&mut rng, &mut g, &mut model, &mut next_id, &root);
            }
            let snap = g.commit(&format!("step {step}"));
            let ctx = format!("seed {seed} step {step}");
            conservative = conservative.at(&snap).unwrap();
            dynamic = dynamic.at(&snap).unwrap();
            check_definition(&model, &root, &conservative, &format!("{ctx} conservative"));
            check_definition(&model, &root, &dynamic, &format!("{ctx} dynamic"));
            // A multi-commit jump from a random ancestor or the base.
            let (old, _) = &history[rng.below(history.len() as u64) as usize];
            let policy = if rng.below(2) == 0 {
                UpdatePolicy::Dynamic
            } else {
                UpdatePolicy::Conservative
            };
            let jump = Dominators::build_with(old, &root, policy)
                .unwrap()
                .at(&snap)
                .unwrap();
            check_definition(&model, &root, &jump, &format!("{ctx} jump"));
            let s = dynamic.stats();
            totals[0] += u64::from(dynamic.mode() == UpdateMode::Incremental);
            totals[1] += s.affected_nodes;
            totals[2] += s.reached_nodes;
            totals[3] += s.recomputed_regions;
            totals[4] += s.lost_nodes;
            totals[5] += u64::from(conservative.mode() == UpdateMode::Incremental);
            history.push((snap, model.clone()));
        }
        // Every retained version still answers for its own content.
        let (old, old_model) = &history[history.len() / 2];
        check_definition(
            old_model,
            &root,
            &dominators(old, &root).unwrap(),
            "retained",
        );
    }
    // The incremental machinery was exercised, not bypassed by rebuilds.
    assert!(totals.iter().all(|&t| t > 50), "{totals:?}");
}

#[test]
fn random_branching_histories_match_lengauer_tarjan() {
    let mut incremental = [0u64; 2];
    for seed in 0..40u64 {
        let mut rng = Rng::new(0xD0D0_0000 + seed);
        let directed = seed % 4 != 3;
        let n = 30 + rng.below(40) as usize;
        let model = random_flow_model(&mut rng, directed, n, n * 3 / 4, n / 3);
        let root = "v000".to_string();
        let mut g = model.build();
        let base = g.commit("base");
        let indexes = [
            Dominators::build(&base, &root).unwrap(),
            Dominators::build_with(&base, &root, UpdatePolicy::Dynamic).unwrap(),
        ];
        // Several branches from the base and from intermediate versions, each advanced along
        // its own chain of commits; siblings must not disturb each other.
        let mut tips: Vec<(Graph, Model, [Dominators; 2])> =
            vec![(g.commit("").branch(), model.clone(), indexes)];
        let mut next_id = 0;
        for step in 0..30 {
            let pick = rng.below(tips.len() as u64) as usize;
            if rng.below(4) == 0 && tips.len() < 4 {
                let (w, m, idx) = &tips[pick];
                let head = w.head().unwrap_or_else(|| idx[0].snapshot().clone());
                let fork = (head.branch(), m.clone(), idx.clone());
                tips.push(fork);
                continue;
            }
            let (w, m, idx) = &mut tips[pick];
            for _ in 0..1 + rng.below(4) {
                random_edit(&mut rng, w, m, &mut next_id, &root);
            }
            let snap = w.commit(&format!("step {step}"));
            for (k, index) in idx.iter_mut().enumerate() {
                *index = index.at(&snap).unwrap();
                check_static(
                    &snap,
                    &root,
                    index,
                    &format!("seed {seed} step {step} policy {k}"),
                );
                incremental[k] += u64::from(index.mode() == UpdateMode::Incremental);
            }
        }
        // Every branch tip still answers for its own content.
        for (_, m, idx) in &tips {
            for index in idx {
                assert_eq!(index.reachable_count(), m.reachable(&root).len());
                check_static(index.snapshot(), &root, index, &format!("seed {seed} tip"));
            }
        }
    }
    assert!(incremental.iter().all(|&t| t > 200), "{incremental:?}");
}

#[test]
fn multigraph_lineages_follow_the_projection() {
    for seed in 0..30u64 {
        let mut rng = Rng::new(0x3ABC + seed);
        let directed = seed % 2 == 0;
        let mut g = Graph::new_multi(directed);
        let names: Vec<String> = (0..10).map(|i| format!("v{i:03}")).collect();
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        let mut keys: Vec<(String, String, Arc<str>)> = Vec::new();
        let none = || Vec::<(String, Value)>::new();
        for w in names.windows(2) {
            let key = g.add_parallel_edge(&w[0], &w[1], None, 1, none()).unwrap();
            keys.push((w[0].clone(), w[1].clone(), key));
        }
        let base = g.commit("base");
        let mut conservative = Dominators::build(&base, "v000").unwrap();
        let mut dynamic = Dominators::build_with(&base, "v000", UpdatePolicy::Dynamic).unwrap();
        for step in 0..25 {
            for _ in 0..1 + rng.below(3) {
                if rng.below(3) == 0 && !keys.is_empty() {
                    let i = rng.below(keys.len() as u64) as usize;
                    let (u, v, key) = keys.swap_remove(i);
                    g.remove_parallel_edge(&u, &v, &key).unwrap();
                } else {
                    let (u, v) = (rng.pick(&names).clone(), rng.pick(&names).clone());
                    let key = g
                        .add_parallel_edge(&u, &v, None, rng.below(5), none())
                        .unwrap();
                    keys.push((u, v, key));
                }
            }
            let snap = g.commit(&format!("step {step}"));
            conservative = conservative.at(&snap).unwrap();
            dynamic = dynamic.at(&snap).unwrap();
            for index in [&conservative, &dynamic] {
                check_static(&snap, "v000", index, &format!("seed {seed} step {step}"));
            }
        }
    }
}

/// Every insertion between reachable nodes changes exactly the nodes whose immediate dominator
/// differs in a fresh build, and moves exactly their subtrees in the new tree.
#[test]
fn insertions_report_exactly_the_affected_and_moved_nodes() {
    let mut searched = 0;
    for seed in 0..400u64 {
        let mut rng = Rng::new(0xAFFE + seed);
        let n = 5 + rng.below(25) as usize;
        let chain = rng.below(n as u64) as usize;
        let model = random_flow_model(&mut rng, true, n, chain, n / 2);
        let names: Vec<String> = model.nodes.iter().cloned().collect();
        let (u, v) = (rng.pick(&names).clone(), rng.pick(&names).clone());
        let reachable = model.reachable("v000");
        if u == v
            || model.edges.contains_key(&(u.clone(), v.clone()))
            || !reachable.contains(&u)
            || !reachable.contains(&v)
        {
            continue;
        }
        let mut g = model.build();
        let base = g.commit("base");
        let index = Dominators::build(&base, "v000").unwrap();
        g.add_edge(&u, &v, 1).unwrap();
        let target = g.commit("arc");
        let next = index.at(&target).unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        let before: BTreeMap<String, String> = pairs(&index.tree()).into_iter().collect();
        let after: BTreeMap<String, String> = pairs(&dominator_tree(&target, "v000").unwrap())
            .into_iter()
            .collect();
        let affected: Vec<&String> = after.keys().filter(|w| before[*w] != after[*w]).collect();
        // Subtree sizes in the new tree.
        let size = |w: &String| {
            after
                .keys()
                .filter(|x| {
                    let mut cur = *x;
                    loop {
                        if cur == w {
                            return true;
                        }
                        match after.get(cur) {
                            Some(p) => cur = p,
                            None => return false,
                        }
                    }
                })
                .count() as u64
        };
        let moved: u64 = affected.iter().map(|w| size(w)).sum();
        let s = next.stats();
        assert_eq!(
            s.affected_nodes,
            affected.len() as u64,
            "seed {seed}: {u} -> {v}"
        );
        assert_eq!(s.moved_nodes, moved, "seed {seed}: {u} -> {v}");
        assert_eq!(
            s.searched_insertions,
            u64::from(!affected.is_empty()),
            "seed {seed}"
        );
        assert_eq!((s.reached_nodes, s.recomputed_regions), (0, 0));
        // Every affected node now hangs under the same node.
        let parents: BTreeSet<&String> = affected.iter().map(|w| &after[*w]).collect();
        assert!(parents.len() <= 1, "seed {seed}: {parents:?}");
        searched += u64::from(!affected.is_empty());
    }
    assert!(searched > 40, "{searched}");
}

#[test]
fn exact_counters_on_tiny_graphs() {
    // A diamond r -> {a, b} -> c plus an unreachable z -> c: the build scans the 4 outgoing
    // entries of the reachable nodes and the 5 incoming entries of a, b and c (z -> c included).
    let mut g = Graph::directed();
    g.add_nodes(["r", "a", "b", "c", "z"]).unwrap();
    g.add_edges([
        ("r", "a", 1),
        ("r", "b", 1),
        ("a", "c", 1),
        ("b", "c", 1),
        ("z", "c", 1),
    ])
    .unwrap();
    let index = Dominators::build(&g.commit(""), "r").unwrap();
    let s = index.stats();
    assert_eq!(
        (s.mode, s.scanned_edges, s.reason.clone()),
        (UpdateMode::Build, 9, None)
    );
    assert_eq!(index.reachable_count(), 4);
    // A chain r -> p -> q -> s -> t and a leaf r -> o: the arc r -> q moves q's subtree
    // {q, s, t}. The search scans q's, s's and t's outgoing entries (one, one, none).
    let mut g = Graph::directed();
    g.add_nodes(["r", "p", "q", "s", "t", "o"]).unwrap();
    g.add_edges([
        ("r", "p", 1),
        ("p", "q", 1),
        ("q", "s", 1),
        ("s", "t", 1),
        ("r", "o", 1),
    ])
    .unwrap();
    let index = Dominators::build(&g.commit(""), "r").unwrap();
    g.add_edge("r", "q", 1).unwrap();
    let next = index.at(&g.commit("shortcut")).unwrap();
    let s = next.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert_eq!(
        (s.version_steps, s.changed_edges, s.scanned_edges),
        (1, 1, 2)
    );
    assert_eq!(
        (s.searched_insertions, s.affected_nodes, s.moved_nodes),
        (1, 1, 3)
    );
    assert_eq!(next.idom("q").unwrap().as_deref(), Some("r"));
    assert_eq!(next.idom("t").unwrap().as_deref(), Some("s"));
    assert!(s.copied_blocks > 0);
    // Arcs into a dominator of their tail, a self-loop and an arc between siblings change
    // nothing and search nothing.
    g.add_edges([("t", "q", 1), ("s", "r", 1), ("t", "t", 1), ("o", "p", 1)])
        .unwrap();
    let quiet = next.at(&g.commit("quiet")).unwrap();
    let s = quiet.stats();
    assert_eq!(
        (
            s.mode,
            s.changed_edges,
            s.searched_insertions,
            s.scanned_edges
        ),
        (UpdateMode::Incremental, 4, 0, 0)
    );
    assert_eq!(quiet.tree(), next.tree());
}

#[test]
fn arcs_into_unreachable_parts_hang_them_under_the_tail() {
    // r -> a -> b -> c, and an unreachable x -> y -> c. The arc r -> x makes x and y reachable
    // (x under r, y under x); y -> c then acts like an arc r -> c and moves c under r.
    let mut g = Graph::directed();
    g.add_nodes(["r", "a", "b", "c", "x", "y"]).unwrap();
    g.add_edges([
        ("r", "a", 1),
        ("a", "b", 1),
        ("b", "c", 1),
        ("x", "y", 1),
        ("y", "c", 1),
    ])
    .unwrap();
    let index = Dominators::build(&g.commit(""), "r").unwrap();
    assert!(!index.is_reachable("x").unwrap() && index.idom("y").unwrap().is_none());
    g.add_edge("r", "x", 1).unwrap();
    let next = index.at(&g.commit("link")).unwrap();
    let s = next.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert_eq!(
        (s.reached_nodes, s.searched_insertions, s.affected_nodes),
        (2, 1, 1)
    );
    assert_eq!(
        pairs(&next.tree()),
        [("a", "r"), ("b", "a"), ("c", "r"), ("x", "r"), ("y", "x")]
            .map(|(a, b)| (a.to_string(), b.to_string()))
    );
    assert!(next.dominates("x", "y").unwrap() && !next.dominates("a", "c").unwrap());
    // An arc from an unreachable node changes nothing.
    g.add_nodes(["u", "w"]).unwrap();
    g.add_edge("u", "a", 1).unwrap();
    g.add_edge("w", "u", 1).unwrap();
    let quiet = next.at(&g.commit("dead code")).unwrap();
    assert_eq!(
        (quiet.stats().reached_nodes, quiet.tree()),
        (0, next.tree())
    );
}

#[test]
fn conservative_policy_rebuilds_on_removals_with_a_reason() {
    let mut g = Graph::directed();
    g.add_nodes(["r", "a", "b"]).unwrap();
    g.add_edges([("r", "a", 1), ("a", "b", 1), ("r", "b", 1)])
        .unwrap();
    let index = Dominators::build(&g.commit(""), "r").unwrap();
    g.remove_edge("r", "b").unwrap();
    let next = index.at(&g.commit("cut")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    let reason = next.stats().reason.clone().unwrap();
    assert!(reason.contains("removed"), "{reason}");
    assert_eq!(next.idom("b").unwrap().as_deref(), Some("a"));
    // A removal undone in a later commit still rebuilds (every commit is checked).
    g.remove_edge("a", "b").unwrap();
    let mid = g.commit("drop");
    g.add_edge("a", "b", 1).unwrap();
    let back = next.at(&g.commit("restore")).unwrap();
    assert_eq!(back.mode(), UpdateMode::Rebuild);
    assert!(mid.is_ancestor_of(back.snapshot()));
}

/// A long chain `r -> p01 -> ... -> p12 -> h` keeps the subtrees below `h` small.
fn long_prefix(g: &mut Graph, last: &str) {
    let names: Vec<String> = (1..=12).map(|i| format!("p{i:02}")).collect();
    g.add_node("r").unwrap();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    g.add_node(last).unwrap();
    g.add_edge("r", "p01", 1).unwrap();
    for w in names.windows(2) {
        g.add_edge(&w[0], &w[1], 1).unwrap();
    }
    g.add_edge("p12", last, 1).unwrap();
}

#[test]
fn dynamic_removals_recompute_the_subtree_of_the_heads_dominator() {
    // h -> a -> b -> c and h -> c... c's immediate dominator is a (paths a -> b -> c, a -> c).
    let mut g = Graph::directed();
    long_prefix(&mut g, "h");
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([
        ("h", "a", 1),
        ("a", "b", 1),
        ("b", "c", 1),
        ("a", "c", 1),
        ("c", "d", 1),
    ])
    .unwrap();
    let index = Dominators::build_with(&g.commit(""), "r", UpdatePolicy::Dynamic).unwrap();
    assert_eq!(index.idom("c").unwrap().as_deref(), Some("a"));
    g.remove_edge("a", "c").unwrap();
    let next = index.at(&g.commit("cut")).unwrap();
    let s = next.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    // The subtree of a: {a, b, c, d}.
    assert_eq!(
        (s.recomputed_regions, s.recomputed_nodes, s.lost_nodes),
        (1, 4, 0)
    );
    assert_eq!(next.idom("c").unwrap().as_deref(), Some("b"));
    assert!(next.dominates("b", "d").unwrap());
    check_static(next.snapshot(), "r", &next, "after the cut");
    // Removing a node of the subtree is a removal of the arcs into it.
    let mut w = next.snapshot().branch();
    w.remove_node("b").unwrap();
    let without = next.at(&w.commit("no b")).unwrap();
    let s = without.stats();
    assert_eq!(
        (s.mode, s.recomputed_regions, s.lost_nodes),
        (UpdateMode::Incremental, 1, 2)
    );
    assert!(!without.is_reachable("c").unwrap() && !without.is_reachable("d").unwrap());
    check_static(without.snapshot(), "r", &without, "without b");
}

#[test]
fn removals_that_disconnect_nodes_grow_the_region() {
    // h -> z -> x -> y -> v and h -> d -> v: v's immediate dominator is h. Removing x -> y makes
    // y unreachable; its arc y -> v leaves the subtree of x, so v is hit too and the region grows
    // to the subtree of h, where v now hangs under d. Both runs count their nodes: {x, y}, and the
    // six nodes of the one that replaced it.
    let mut g = Graph::directed();
    long_prefix(&mut g, "h");
    g.add_nodes(["z", "x", "y", "v", "d"]).unwrap();
    g.add_edges([
        ("h", "z", 1),
        ("z", "x", 1),
        ("x", "y", 1),
        ("y", "v", 1),
        ("h", "d", 1),
        ("d", "v", 1),
    ])
    .unwrap();
    let index = Dominators::build_with(&g.commit(""), "r", UpdatePolicy::Dynamic).unwrap();
    assert_eq!(index.idom("v").unwrap().as_deref(), Some("h"));
    g.remove_edge("x", "y").unwrap();
    let next = index.at(&g.commit("cut")).unwrap();
    let s = next.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    assert_eq!(
        (s.recomputed_regions, s.recomputed_nodes, s.lost_nodes),
        (2, 8, 1)
    );
    assert_eq!(next.idom("v").unwrap().as_deref(), Some("d"));
    assert!(!next.is_reachable("y").unwrap());
    check_static(next.snapshot(), "r", &next, "after the cut");
}

#[test]
fn removed_back_arcs_and_dead_arcs_need_no_recomputation() {
    // A loop h -> a -> b -> a: b -> a enters a dominator of its tail. u -> a starts at an
    // unreachable node.
    let mut g = Graph::directed();
    long_prefix(&mut g, "h");
    g.add_nodes(["a", "b", "u"]).unwrap();
    g.add_edges([
        ("h", "a", 1),
        ("a", "b", 1),
        ("b", "a", 1),
        ("u", "a", 1),
        ("b", "r", 1),
    ])
    .unwrap();
    let index = Dominators::build_with(&g.commit(""), "r", UpdatePolicy::Dynamic).unwrap();
    g.remove_edges([("b", "a"), ("u", "a"), ("b", "r")])
        .unwrap();
    let next = index.at(&g.commit("drop")).unwrap();
    let s = next.stats();
    assert_eq!(
        (s.mode, s.recomputed_regions, s.scanned_edges),
        (UpdateMode::Incremental, 0, 0)
    );
    assert_eq!(next.tree(), index.tree());
}

#[test]
fn removals_affecting_most_of_the_tree_rebuild_with_a_reason() {
    // Every node hangs under the root: a removal there recomputes everything.
    let mut g = Graph::directed();
    g.add_nodes(["r", "a", "b", "c"]).unwrap();
    g.add_edges([("r", "a", 1), ("r", "b", 1), ("a", "c", 1), ("b", "c", 1)])
        .unwrap();
    let index = Dominators::build_with(&g.commit(""), "r", UpdatePolicy::Dynamic).unwrap();
    g.remove_edge("b", "c").unwrap();
    let next = index.at(&g.commit("cut")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    let reason = next.stats().reason.clone().unwrap();
    assert!(
        reason.contains("more than half of the 4 reachable nodes"),
        "{reason}"
    );
    assert_eq!(next.idom("c").unwrap().as_deref(), Some("a"));
}

#[test]
fn updates_over_the_work_budget_rebuild_with_a_reason() {
    // Shortcuts from the root into a 20,000-node chain: each moves the rest of the chain, a
    // scanned entry and a write per moved node. One that moves 5,000 nodes stays within the
    // budget of (bound + 2m) / 4 = 15,000; a second one does not.
    let names: Vec<String> = (0..20_000).map(|i| format!("c{i:05}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    g.add_edges(names.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
        .unwrap();
    let base = g.commit("chain");
    let index = Dominators::build(&base, "c00000").unwrap();
    let mut one = base.branch();
    one.add_edge("c00000", "c15000", 1).unwrap();
    let small = index.at(&one.commit("one")).unwrap();
    assert_eq!(small.mode(), UpdateMode::Incremental, "{:?}", small.stats());
    assert_eq!(small.stats().moved_nodes, 5_000);
    let mut two = base.branch();
    for k in ["c15000", "c15100"] {
        two.add_edge("c00000", k, 1).unwrap();
    }
    let big = index.at(&two.commit("two")).unwrap();
    assert_eq!(big.mode(), UpdateMode::Rebuild);
    let reason = big.stats().reason.clone().unwrap();
    assert!(reason.contains("work budget of 15000"), "{reason}");
    check_static(big.snapshot(), "c00000", &big, "rebuilt");
    // The abandoned attempt's work is counted with the rebuild's.
    let fresh = Dominators::build(big.snapshot(), "c00000").unwrap();
    assert!(big.stats().scanned_edges > fresh.stats().scanned_edges);
    // An arc into a 3,000-node unreachable chain: the search for the new part fits the budget
    // of 4,096 (its floor), Lengauer–Tarjan on it does not and stops early.
    let mut g = Graph::directed();
    g.add_nodes(names[..100].iter().map(String::as_str))
        .unwrap();
    g.add_edges(
        names[..100]
            .windows(2)
            .map(|w| (w[0].as_str(), w[1].as_str(), 1)),
    )
    .unwrap();
    let dead: Vec<String> = (0..3_000).map(|i| format!("d{i:04}")).collect();
    g.add_nodes(dead.iter().map(String::as_str)).unwrap();
    g.add_edges(dead.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
        .unwrap();
    let index = Dominators::build(&g.commit("dead code"), "c00000").unwrap();
    assert_eq!(index.reachable_count(), 100);
    g.add_edge("c00099", "d0000", 1).unwrap();
    let woken = index.at(&g.commit("call")).unwrap();
    let s = woken.stats();
    assert_eq!(s.mode, UpdateMode::Rebuild, "{s:?}");
    assert!(
        s.reason.as_deref().unwrap().contains("work budget of 4096"),
        "{s:?}"
    );
    // The search scanned 2,999 entries, Lengauer–Tarjan stopped when the rest of the budget was
    // used up; the rebuild then scanned all 3,100 reachable nodes' arcs both ways.
    assert_eq!(s.scanned_edges, 4_096 + 2 * 3_099);
    assert_eq!(woken.reachable_count(), 3_100);
}

#[test]
fn lists_over_the_work_budget_are_not_counted() {
    // An arc that moves a hub needs the list of the hub, 5,000 entries against a budget of 4,096:
    // it stays unread. In the second graph the search for new nodes reads the 3,000 arcs out of a
    // hub, and Lengauer–Tarjan the first 1,096 of them again.
    let leaves: Vec<String> = (0..5_000).map(|i| format!("l{i:04}")).collect();
    for (count, linked, attempt) in [(5_000, true, 0), (3_000, false, 4_096)] {
        let leaves = &leaves[..count];
        let mut g = Graph::directed();
        g.add_nodes(["r", "a", "hub"]).unwrap();
        g.add_nodes(leaves).unwrap();
        g.add_edge("r", "a", 1).unwrap();
        g.add_edges(leaves.iter().map(|l| ("hub", l.as_str(), 1)))
            .unwrap();
        if linked {
            g.add_edge("a", "hub", 1).unwrap();
        }
        let index = Dominators::build(&g.commit("hub"), "r").unwrap();
        g.add_edge("r", "hub", 1).unwrap();
        let next = index.at(&g.commit("arc")).unwrap();
        let reason = next.stats().reason.as_deref().unwrap();
        assert!(reason.contains("work budget of 4096"), "{reason}");
        let fresh = Dominators::build(next.snapshot(), "r").unwrap();
        assert_eq!(
            next.stats().scanned_edges - fresh.stats().scanned_edges,
            attempt
        );
    }
}

#[test]
fn errors_and_lineage_rules() {
    let mut g = Graph::directed();
    g.add_nodes(["r", "a"]).unwrap();
    g.add_edge("r", "a", 1).unwrap();
    let base = g.commit("base");
    assert!(matches!(
        Dominators::build(&base, "zz").unwrap_err(),
        Error::NodeNotFound(_)
    ));
    let index = Dominators::build(&base, "r").unwrap();
    for e in [
        index.idom("zz").unwrap_err(),
        index.dominates("r", "zz").unwrap_err(),
        index.dominates("zz", "r").unwrap_err(),
        index.is_reachable("zz").unwrap_err(),
    ] {
        assert!(matches!(e, Error::NodeNotFound(_)), "{e:?}");
    }
    assert_eq!(index.idom("r").unwrap(), None);
    assert!(index.dominates("r", "r").unwrap() && index.dominates("r", "a").unwrap());
    assert!(!index.dominates("a", "r").unwrap());
    let mut sibling = base.branch();
    sibling.add_node("b").unwrap();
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
    let other = Graph::directed().commit("");
    assert_eq!(index.at(&other).unwrap_err(), Error::UnrelatedLineage);
    assert_eq!(index.at(&base).unwrap().mode(), UpdateMode::Build);
    // The root removed: the index cannot follow (and is unchanged).
    let mut w = right.branch();
    w.remove_node("r").unwrap();
    let gone = w.commit("no root");
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        assert_eq!(
            index.with_policy(policy).at(&gone).unwrap_err(),
            Error::SourceMissing("r".into())
        );
    }
    let switched = index.with_policy(UpdatePolicy::Dynamic);
    assert_eq!(
        (index.policy(), switched.policy()),
        (UpdatePolicy::Conservative, UpdatePolicy::Dynamic)
    );
    assert_eq!(
        (switched.version_id(), &*switched.root()),
        (index.version_id(), "r")
    );
    assert_eq!(switched.at(&right).unwrap().policy(), UpdatePolicy::Dynamic);
    // Unreachable nodes dominate nothing and are dominated by nothing.
    let mut w = base.branch();
    w.add_node("u").unwrap();
    let with_u = index.at(&w.commit("u")).unwrap();
    assert!(!with_u.dominates("u", "u").unwrap() && !with_u.dominates("r", "u").unwrap());
    assert!(format!("{with_u:?}").contains("Dominators"));
}

#[test]
fn long_chains_do_not_overflow_the_stack() {
    let names: Vec<String> = (0..100_000).map(|i| format!("v{i:06}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    g.add_edges(names.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
        .unwrap();
    let base = g.commit("chain");
    let index = Dominators::build_with(&base, &names[0], UpdatePolicy::Dynamic).unwrap();
    assert!(index.dominates(&names[0], &names[99_999]).unwrap());
    assert!(index.dominates(&names[51_234], &names[99_999]).unwrap());
    assert!(!index.dominates(&names[99_999], &names[51_234]).unwrap());
    g.add_edge(&names[40_000], &names[90_000], 1).unwrap();
    g.remove_edge(&names[99_998], &names[99_999]).unwrap();
    let next = index.at(&g.commit("shortcut and cut")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental, "{:?}", next.stats());
    assert_eq!(
        next.idom(&names[90_000]).unwrap().as_deref(),
        Some(names[40_000].as_str())
    );
    assert!(!next.dominates(&names[60_000], &names[95_000]).unwrap());
    assert!(next.dominates(&names[40_000], &names[95_000]).unwrap());
    assert!(!next.is_reachable(&names[99_999]).unwrap());
    let tree = next.tree();
    assert_eq!(tree.len(), 99_998);
    assert_eq!(tree, dominator_tree(next.snapshot(), &names[0]).unwrap());
}

#[test]
fn recomputed_nodes_that_stay_the_same_cost_no_writes() {
    // Every inner node has an arc from x, so removing one between two of them changes no entry.
    // The enumeration (1,366 entries) and the local run (1,365 out and 1,365 in) spend the
    // whole budget of 4,096.
    let inside: Vec<String> = (0..37).map(|i| i.to_string()).collect();
    let outside: Vec<String> = (0..37).map(|i| format!("a{i}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(["r", "x"]).unwrap();
    g.add_nodes(inside.iter().chain(&outside)).unwrap();
    g.add_edge("r", "x", 1).unwrap();
    g.add_edges(outside.iter().map(|v| ("r", v.as_str(), 1)))
        .unwrap();
    g.add_edges(inside.iter().map(|v| ("x", v.as_str(), 1)))
        .unwrap();
    for u in &inside {
        for v in &inside {
            if u != v && !(u == "0" && ["2", "3", "4"].contains(&v.as_str())) {
                g.add_edge(u, v, 1).unwrap();
            }
        }
    }
    let index = Dominators::build_with(&g.commit(""), "r", UpdatePolicy::Dynamic).unwrap();
    g.remove_edge("0", "1").unwrap();
    let next = index.at(&g.commit("redundant arc")).unwrap();
    let s = next.stats();
    assert_eq!(s.mode, UpdateMode::Incremental, "{s:?}");
    assert_eq!((s.scanned_edges, s.copied_blocks), (4_096, 0));
    assert_eq!(next.tree(), index.tree());
    check_static(next.snapshot(), "r", &next, "after the removal");
}

#[test]
fn recomputed_regions_count_when_the_update_then_rebuilds() {
    // Removing a -> b recomputes the subtree of a, {a, b}. b is lost, so c, the head of its arc,
    // is hit under the root.
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b", "c"]).unwrap();
    g.add_edges([("s", "a", 1), ("a", "b", 1), ("b", "c", 1), ("s", "c", 1)])
        .unwrap();
    let index = Dominators::build_with(&g.commit(""), "s", UpdatePolicy::Dynamic).unwrap();
    g.remove_edge("a", "b").unwrap();
    let target = g.commit("cut");
    let next = index.at(&target).unwrap();
    let s = next.stats();
    assert_eq!(s.mode, UpdateMode::Rebuild, "{s:?}");
    assert_eq!((s.recomputed_regions, s.recomputed_nodes), (1, 2));
    let fresh = dominators(&target, "s").unwrap();
    assert_eq!((s.scanned_edges, fresh.stats().scanned_edges), (8, 5));
    assert_eq!(next.tree(), fresh.tree());
}

#[test]
fn a_row_that_an_insertion_does_not_read_is_not_counted() {
    // The arcs r -> a00 ... r -> a64 move one node each. 64 moves use 4,031 entries and 64
    // writes of the budget of 4,096; the last unit is not enough for the entry and the write of a64.
    let a: Vec<String> = (0..65).map(|i| format!("a{i:02}")).collect();
    let l: Vec<String> = (0..63).map(|i| i.to_string()).collect();
    let mut g = Graph::directed();
    g.add_nodes(["r", "p"]).unwrap();
    g.add_nodes(a.iter().chain(&l)).unwrap();
    g.add_edges([("r", "p", 1), ("a64", "r", 1)]).unwrap();
    g.add_edges(l.iter().map(|x| ("r", x.as_str(), 1))).unwrap();
    g.add_edges(a.iter().map(|x| ("p", x.as_str(), 1))).unwrap();
    for x in &a[..64] {
        for v in &l {
            if (x.as_str(), v.as_str()) != ("a00", "0") {
                g.add_edge(x, v, 1).unwrap();
            }
        }
    }
    let index = dominators(&g.commit(""), "r").unwrap();
    g.add_edges(a.iter().map(|x| ("r", x.as_str(), 1))).unwrap();
    let target = g.commit("shortcuts");
    let next = index.at(&target).unwrap();
    let fresh = dominators(&target, "r").unwrap();
    let s = next.stats();
    assert_eq!((s.mode, s.moved_nodes), (UpdateMode::Rebuild, 64), "{s:?}");
    assert_eq!(s.scanned_edges - fresh.stats().scanned_edges, 4_031);
    assert_eq!(next.tree(), fresh.tree());
}

//! The incremental minimum spanning forest against independent oracles: Kruskal's algorithm on
//! a plain-map model, a certificate check of the cycle property, and the static
//! `minimum_spanning_forest`, over random branching histories under both policies.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use chronograph_core::{
    Error, Graph, Snapshot, SpanningForest, UpdateMode, UpdatePolicy, Value,
    minimum_spanning_forest, spanning_forest,
};
use common::{Model, Rng};

type Forest = Vec<(String, String, u64)>;

/// Kruskal on the model: edges sorted by (weight, smaller ID, larger ID), union-find on IDs.
fn kruskal(m: &Model) -> Forest {
    let mut edges: Vec<(u64, &String, &String)> = m
        .edges
        .iter()
        .filter(|((u, v), _)| u != v)
        .map(|((u, v), w)| (*w, u, v))
        .collect();
    edges.sort();
    let mut parent: BTreeMap<&String, &String> = m.nodes.iter().map(|n| (n, n)).collect();
    fn find<'a>(parent: &BTreeMap<&'a String, &'a String>, mut x: &'a String) -> &'a String {
        while parent[x] != x {
            x = parent[x];
        }
        x
    }
    let mut out = Vec::new();
    for (w, u, v) in edges {
        let (ru, rv) = (find(&parent, u), find(&parent, v));
        if ru != rv {
            parent.insert(ru, rv);
            out.push((u.clone(), v.clone(), w));
        }
    }
    out.sort();
    out
}

/// Checks the cycle-property certificate: `forest` is a spanning forest of the model's graph
/// (its edges exist with their weights, it has no cycle and connects every component), and
/// every other edge is heavier, in the (weight, smaller ID, larger ID) order, than every forest
/// edge on the forest path between its endpoints. With no ties in that order this
/// characterizes the unique minimum spanning forest.
fn certify(m: &Model, forest: &Forest, ctx: &str) {
    let mut adj: BTreeMap<&str, Vec<(&str, u64)>> = BTreeMap::new();
    for (u, v, w) in forest {
        assert!(u < v, "{ctx}: edge ({u}, {v}) not canonical");
        assert_eq!(m.weight(u, v), Some(*w), "{ctx}: ({u}, {v}) is not an edge");
        adj.entry(u).or_default().push((v, *w));
        adj.entry(v).or_default().push((u, *w));
    }
    let components: BTreeSet<Vec<String>> = m
        .nodes
        .iter()
        .map(|n| m.component(n).into_iter().collect())
        .collect();
    assert_eq!(
        forest.len() + components.len(),
        m.nodes.len(),
        "{ctx}: not a spanning forest"
    );
    // The forest path between u and v as a list of edges (u, v, w) with u < v.
    let path = |s: &str, t: &str| -> Option<Vec<(String, String, u64)>> {
        let mut prev: BTreeMap<&str, (&str, u64)> = BTreeMap::new();
        let mut stack = vec![s];
        let mut seen = BTreeSet::from([s]);
        while let Some(x) = stack.pop() {
            for &(y, w) in adj.get(x).map(Vec::as_slice).unwrap_or(&[]) {
                if seen.insert(y) {
                    prev.insert(y, (x, w));
                    stack.push(y);
                }
            }
        }
        if !seen.contains(t) {
            return None;
        }
        let mut out = Vec::new();
        let mut x = t;
        while x != s {
            let (p, w) = prev[x];
            let (a, b) = if p < x { (p, x) } else { (x, p) };
            out.push((a.to_string(), b.to_string(), w));
            x = p;
        }
        Some(out)
    };
    let in_forest: BTreeSet<(&str, &str)> = forest
        .iter()
        .map(|(u, v, _)| (u.as_str(), v.as_str()))
        .collect();
    for ((u, v), w) in &m.edges {
        if u == v || in_forest.contains(&(u.as_str(), v.as_str())) {
            continue;
        }
        let edges = path(u, v).unwrap_or_else(|| panic!("{ctx}: ({u}, {v}) crosses two trees"));
        for (a, b, fw) in edges {
            assert!(
                (fw, &a, &b) < (*w, u, v),
                "{ctx}: ({u}, {v}, {w}) is lighter than forest edge ({a}, {b}, {fw})"
            );
        }
    }
}

fn listed(index: &SpanningForest) -> Forest {
    index
        .edges()
        .into_iter()
        .map(|(u, v, w)| (u.to_string(), v.to_string(), w))
        .collect()
}

/// Compares an index with the oracles and with its own aggregates.
fn check(m: &Model, index: &SpanningForest, ctx: &str) {
    let expected = kruskal(m);
    let got = listed(index);
    assert_eq!(got, expected, "{ctx}: {:?}", index.stats());
    certify(m, &got, ctx);
    assert_eq!(
        index.edges(),
        minimum_spanning_forest(index.snapshot()).unwrap()
    );
    assert_eq!(index.edge_count(), expected.len(), "{ctx}");
    let total: u128 = expected.iter().map(|e| u128::from(e.2)).sum();
    assert_eq!(index.total_weight(), total, "{ctx}");
    for (u, v) in m.edges.keys() {
        let member = expected.iter().any(|e| (&e.0, &e.1) == (u, v));
        assert_eq!(index.in_forest(u, v).unwrap(), member, "{ctx}: ({u}, {v})");
        assert_eq!(index.in_forest(v, u).unwrap(), member, "{ctx}: ({v}, {u})");
    }
}

/// One random edit of a simple graph, mirrored in the model. Weights come from a small range
/// so that ties are frequent.
fn random_edit(rng: &mut Rng, g: &mut Graph, m: &mut Model, next_id: &mut usize) {
    let nodes: Vec<String> = m.nodes.iter().cloned().collect();
    let edges: Vec<(String, String)> = m.edges.keys().cloned().collect();
    let w = rng.below(4);
    match rng.below(12) {
        0 => {
            let id = format!("n{next_id:03}");
            *next_id += 1;
            g.add_node(&id).unwrap();
            m.nodes.insert(id);
        }
        1 if nodes.len() > 2 => {
            let id = rng.pick(&nodes).clone();
            g.remove_node(&id).unwrap();
            m.nodes.remove(&id);
            m.edges.retain(|(u, v), _| u != &id && v != &id);
        }
        2..=4 if !edges.is_empty() => {
            let (u, v) = rng.pick(&edges).clone();
            g.remove_edge(&u, &v).unwrap();
            m.edges.remove(&(u, v));
        }
        5..=6 if !edges.is_empty() => {
            let (u, v) = rng.pick(&edges).clone();
            g.set_weight(&u, &v, w).unwrap();
            m.edges.insert((u, v), w);
        }
        _ if !nodes.is_empty() => {
            let u = rng.pick(&nodes).clone();
            let v = rng.pick(&nodes).clone();
            let k = m.key(&u, &v);
            if let std::collections::btree_map::Entry::Vacant(slot) = m.edges.entry(k) {
                g.add_edge(&u, &v, w).unwrap();
                slot.insert(w);
            }
        }
        _ => {}
    }
}

struct Version {
    snapshot: Snapshot,
    model: Model,
    parent: Option<usize>,
    /// Conservative and dynamic indexes, each derived from the parent's with `at`.
    index: [SpanningForest; 2],
}

#[test]
fn random_branching_histories_match_kruskal_under_both_policies() {
    let mut modes = BTreeMap::<(usize, &str), u64>::new();
    let mut work = [0u64; 4];
    for seed in 0..48u64 {
        let mut rng = Rng::new(0x05F0_EE57 + seed);
        let base_model = common::random_model(&mut rng, false, 10, 18, 3);
        let base = base_model.build().commit("base");
        let mut versions = vec![Version {
            index: [
                spanning_forest(&base).unwrap(),
                SpanningForest::build_with(&base, UpdatePolicy::Dynamic).unwrap(),
            ],
            snapshot: base,
            model: base_model,
            parent: None,
        }];
        let mut next_id = 0;
        for step in 0..24 {
            // Branch from a random version (recent ones more often), so siblings abound.
            let pick = versions.len() - 1 - (rng.below(versions.len() as u64) as usize) / 2;
            let parent = &versions[pick];
            let mut g = parent.snapshot.branch();
            let mut model = parent.model.clone();
            for commit in 0..1 + rng.below(2) {
                for _ in 0..1 + rng.below(4) {
                    random_edit(&mut rng, &mut g, &mut model, &mut next_id);
                }
                if commit == 0 && rng.below(3) == 0 {
                    g.commit("intermediate");
                }
            }
            let snap = g.commit(&format!("step {step}"));
            let mut index = parent.index.clone();
            for (i, policy) in ["conservative", "dynamic"].into_iter().enumerate() {
                index[i] = index[i].at(&snap).unwrap();
                let ctx = format!("seed {seed} step {step} {policy}");
                check(&model, &index[i], &ctx);
                *modes.entry((i, index[i].mode().as_str())).or_default() += 1;
                let s = index[i].stats();
                work[0] += s.swapped_edges;
                work[1] += s.reconnected_edges;
                work[2] += s.removed_edges;
                work[3] += s.inserted_edges;
            }
            // From a random ancestor, built with either policy.
            let mut ancestor = pick;
            while rng.below(2) == 0
                && let Some(p) = versions[ancestor].parent
            {
                ancestor = p;
            }
            for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
                let old = SpanningForest::build_with(&versions[ancestor].snapshot, policy).unwrap();
                let jump = old.at(&snap).unwrap();
                check(
                    &model,
                    &jump,
                    &format!("seed {seed} step {step} jump {policy}"),
                );
            }
            versions.push(Version {
                snapshot: snap,
                model,
                parent: Some(pick),
                index,
            });
        }
        // Advancing siblings never changed an earlier version's index.
        for (i, v) in versions.iter().enumerate() {
            for index in &v.index {
                check(&v.model, index, &format!("seed {seed} version {i} again"));
            }
        }
    }
    let dynamic_incremental = modes.get(&(1, "incremental")).copied().unwrap_or(0);
    let conservative_rebuilds = modes.get(&(0, "rebuild")).copied().unwrap_or(0);
    assert!(dynamic_incremental > 900, "{modes:?}");
    assert!(conservative_rebuilds > 200, "{modes:?}");
    assert!(work.iter().all(|&x| x > 100), "{work:?}");
}

#[test]
fn multigraphs_follow_the_cheapest_parallel_edge() {
    let mut totals = [0u64; 2];
    for seed in 0..24u64 {
        let mut rng = Rng::new(0x3D17 + seed);
        let names: Vec<String> = (0..8).map(|i| format!("m{i}")).collect();
        let mut g = Graph::new_multi(false);
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        // Parallel edges per unordered pair: key -> weight.
        let mut parallel: BTreeMap<(String, String), BTreeMap<String, u64>> = BTreeMap::new();
        let base = g.commit("base");
        let mut index = [
            spanning_forest(&base).unwrap(),
            SpanningForest::build_with(&base, UpdatePolicy::Dynamic).unwrap(),
        ];
        for step in 0..30 {
            for _ in 0..1 + rng.below(4) {
                let u = rng.pick(&names).clone();
                let v = rng.pick(&names).clone();
                let pair = if u <= v { (u, v) } else { (v, u) };
                let w = rng.below(5);
                let keys = parallel.entry(pair.clone()).or_default();
                let existing: Vec<String> = keys.keys().cloned().collect();
                match rng.below(3) {
                    0 if !existing.is_empty() => {
                        let k = rng.pick(&existing).clone();
                        g.remove_parallel_edge(&pair.0, &pair.1, &k).unwrap();
                        keys.remove(&k);
                    }
                    1 if !existing.is_empty() => {
                        let k = rng.pick(&existing).clone();
                        g.set_parallel_edge(&pair.0, &pair.1, &k, w, Vec::<(&str, Value)>::new())
                            .unwrap();
                        keys.insert(k, w);
                    }
                    _ => {
                        let k = g
                            .add_parallel_edge(
                                &pair.0,
                                &pair.1,
                                None,
                                w,
                                Vec::<(&str, Value)>::new(),
                            )
                            .unwrap();
                        keys.insert(k.to_string(), w);
                    }
                }
            }
            let snap = g.commit(&format!("step {step}"));
            let mut model = Model::new(false);
            model.nodes.extend(names.iter().cloned());
            for (pair, keys) in &parallel {
                if let Some(&w) = keys.values().min() {
                    model.edges.insert(pair.clone(), w);
                }
            }
            for (i, x) in index.iter_mut().enumerate() {
                *x = x.at(&snap).unwrap();
                check(
                    &model,
                    x,
                    &format!("multigraph seed {seed} step {step} policy {i}"),
                );
                totals[i] += u64::from(x.mode() == UpdateMode::Incremental);
            }
        }
    }
    assert!(totals[1] > 600, "{totals:?}");
}

#[test]
fn ties_follow_the_id_order() {
    // K6 with equal weights: Kruskal takes a's edges first, so the forest is the star at a;
    // without a it is the star at b.
    let ids = ["a", "b", "c", "d", "e", "f"];
    let mut g = Graph::undirected();
    g.add_nodes(ids).unwrap();
    for (i, u) in ids.iter().enumerate() {
        for v in &ids[i + 1..] {
            g.add_edge(u, v, 7).unwrap();
        }
    }
    let star = SpanningForest::build_with(&g.commit("K6"), UpdatePolicy::Dynamic).unwrap();
    let expect = |center: &str| -> Vec<(String, String, u64)> {
        ids.iter()
            .filter(|&&x| x != center && (center != "b" || x != "a"))
            .map(|x| (center.to_string(), x.to_string(), 7))
            .collect()
    };
    assert_eq!(listed(&star), expect("a"));
    g.remove_node("a").unwrap();
    let without = star.at(&g.commit("no a")).unwrap();
    assert_eq!(without.mode(), UpdateMode::Incremental);
    assert_eq!(listed(&without), expect("b"));
    // A cheaper e-f replaces b-f, the heaviest edge in the order on the path e-b-f.
    g.set_weight("e", "f", 6).unwrap();
    let swapped = without.at(&g.commit("cheaper e-f")).unwrap();
    assert_eq!(swapped.stats().swapped_edges, 1);
    assert!(swapped.in_forest("e", "f").unwrap() && !swapped.in_forest("b", "f").unwrap());
    assert_eq!(
        swapped.edges(),
        minimum_spanning_forest(swapped.snapshot()).unwrap()
    );
}

#[test]
fn updates_report_exact_work_on_a_tiny_graph() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d", "e"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 2), ("c", "d", 3), ("a", "d", 4)])
        .unwrap();
    let v1 = g.commit("cycle");
    let built = SpanningForest::build(&v1).unwrap();
    let s = built.stats();
    assert_eq!(
        (s.mode, s.scanned_edges, s.tree_steps),
        (UpdateMode::Build, 8, 0)
    );
    assert_eq!((built.edge_count(), built.total_weight()), (3, 6));
    // The build roots a-b-c-d at b. The new edge a-c meets the climb from c at b after one
    // link read per endpoint and replaces b-c (2), the heaviest edge on a-b-c, by re-linking c.
    g.add_edge("a", "c", 1).unwrap();
    let v2 = built.at(&g.commit("chord")).unwrap();
    let s = v2.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert_eq!((s.version_steps, s.changed_edges), (1, 1));
    assert_eq!((s.scanned_edges, s.tree_steps), (0, 2));
    assert_eq!((s.inserted_edges, s.swapped_edges), (1, 1));
    assert_eq!((s.removed_edges, s.reconnected_edges), (0, 0));
    assert_eq!(s.copied_blocks, 2, "one trie path (root and leaf) copied");
    assert_eq!(v2.total_weight(), 5);
    // Dynamic: cutting c-d reads d's two entries and two of c's (a, then b, the only crossing
    // candidate of the other side); d has none (a-d is offered later, c-d is gone). The cheaper
    // a-d then joins the two trees after three link reads.
    g.remove_edge("c", "d").unwrap();
    g.set_weight("a", "d", 2).unwrap();
    g.remove_node("e").unwrap();
    let v3 = v2
        .with_policy(UpdatePolicy::Dynamic)
        .at(&g.commit("repairs"))
        .unwrap();
    let s = v3.stats();
    assert_eq!(s.mode, UpdateMode::Incremental);
    assert_eq!((s.changed_edges, s.scanned_edges, s.tree_steps), (2, 4, 3));
    assert_eq!((s.inserted_edges, s.removed_edges), (1, 1));
    assert_eq!((s.swapped_edges, s.reconnected_edges), (0, 0));
    assert_eq!(s.copied_blocks, 2);
    assert_eq!((v3.edge_count(), v3.total_weight()), (3, 4));
    assert_eq!(v3.edges(), minimum_spanning_forest(v3.snapshot()).unwrap());
    // The conservative policy rebuilds on the same changes, naming the first removal; the
    // rebuild reads the 8 entries of a-b, b-c, a-c and a-d.
    let rebuilt = v2.at(v3.snapshot()).unwrap();
    let s = rebuilt.stats();
    assert_eq!(s.mode, UpdateMode::Rebuild);
    assert!(s.reason.as_deref().unwrap().contains("removed"), "{s:?}");
    assert_eq!((s.scanned_edges, s.tree_steps, s.copied_blocks), (8, 0, 0));
    assert_eq!(rebuilt.edges(), v3.edges());
    // An empty commit and the same version.
    let same = v3.at(&g.commit("nothing")).unwrap();
    let s = same.stats();
    assert_eq!(
        (s.mode, s.changed_edges, s.copied_blocks),
        (UpdateMode::Incremental, 0, 0)
    );
    assert_eq!(same.edges(), v3.edges());
    assert_eq!(v3.at(v3.snapshot()).unwrap().version_id(), v3.version_id());
}

#[test]
fn work_beyond_the_budget_rebuilds_with_a_reason() {
    // A 3,000-node path rooted at its middle: a chord between its two ends makes the climbs
    // read about 3,000 links, and the fourth chord exceeds max(4096, bound + 2m) = 9,006.
    let n = 3000;
    let ids: Vec<String> = (0..n).map(|i| format!("p{i:04}")).collect();
    let mut g = Graph::undirected();
    g.add_nodes(ids.iter().map(String::as_str)).unwrap();
    g.add_edges(ids.windows(2).map(|p| (p[0].as_str(), p[1].as_str(), 5)))
        .unwrap();
    let base = SpanningForest::build(&g.commit("path")).unwrap();
    for i in 0..4 {
        g.add_edge(&ids[i], &ids[n - 1 - i], 1).unwrap();
    }
    let next = base.at(&g.commit("chords")).unwrap();
    let s = next.stats();
    assert_eq!(s.mode, UpdateMode::Rebuild, "{s:?}");
    assert!(
        s.reason
            .as_deref()
            .unwrap()
            .contains("exceeded the size of the graph"),
        "{s:?}"
    );
    // The abandoned attempt's link reads stay within the budget; the rebuild adds its scan.
    assert!(s.tree_steps <= 9006 && s.tree_steps > 8000, "{s:?}");
    assert_eq!(s.scanned_edges, 2 * (n as u64 - 1 + 4));
    assert_eq!(
        next.edges(),
        minimum_spanning_forest(next.snapshot()).unwrap()
    );
    // One chord stays well within the budget.
    let mut h = base.snapshot().branch();
    h.add_edge(&ids[0], &ids[n - 1], 1).unwrap();
    let one = base.at(&h.commit("one chord")).unwrap();
    assert_eq!(one.mode(), UpdateMode::Incremental, "{:?}", one.stats());
    assert_eq!(
        one.edges(),
        minimum_spanning_forest(one.snapshot()).unwrap()
    );
}

#[test]
fn a_local_edit_copies_a_few_trie_paths() {
    // 20,000 nodes on a ring whose closing edge is the heaviest, so the forest is a path from
    // r00000 to r19999. A cheap chord near its end swaps one path edge and rewrites one or two
    // links: every other trie block stays shared.
    let n = 20_000usize;
    let ids: Vec<String> = (0..n).map(|i| format!("r{i:05}")).collect();
    let mut g = Graph::undirected();
    g.add_nodes(ids.iter().map(String::as_str)).unwrap();
    let mut rng = Rng::new(7);
    g.add_edges((0..n).map(|i| {
        let w = if i + 1 == n { 20 } else { 2 + rng.below(8) };
        (ids[i].as_str(), ids[(i + 1) % n].as_str(), w)
    }))
    .unwrap();
    let base = SpanningForest::build_with(&g.commit("ring"), UpdatePolicy::Dynamic).unwrap();
    g.add_edge(&ids[1], &ids[3], 0).unwrap();
    let next = base.at(&g.commit("chord")).unwrap();
    let s = next.stats();
    assert_eq!(
        (s.mode, s.swapped_edges),
        (UpdateMode::Incremental, 1),
        "{s:?}"
    );
    assert!(s.copied_blocks <= 8, "{s:?}");
    assert!(s.tree_steps <= 8, "{s:?}");
    g.remove_edge(&ids[1], &ids[3]).unwrap();
    let back = next.at(&g.commit("no chord")).unwrap();
    assert_eq!(back.edges(), base.edges());
    assert_eq!(back.mode(), UpdateMode::Incremental);
    // The side of the cut at the path's end is small, so the search reads few entries.
    assert!(back.stats().scanned_edges < 64, "{:?}", back.stats());
}

#[test]
fn directed_graphs_and_lineage_errors_are_rejected() {
    let mut d = Graph::directed();
    d.add_nodes(["a", "b"]).unwrap();
    d.add_edge("a", "b", 1).unwrap();
    let snap = d.commit("");
    assert_eq!(
        spanning_forest(&snap).unwrap_err(),
        Error::RequiresUndirected
    );
    assert_eq!(
        SpanningForest::build_with(&snap, UpdatePolicy::Dynamic).unwrap_err(),
        minimum_spanning_forest(&snap).unwrap_err()
    );
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let base = g.commit("base");
    let index = spanning_forest(&base).unwrap();
    assert!(matches!(
        index.in_forest("a", "zz").unwrap_err(),
        Error::NodeNotFound(_)
    ));
    assert!(!index.in_forest("a", "a").unwrap());
    let mut sibling = base.branch();
    sibling.add_node("s").unwrap();
    let left = sibling.commit("left");
    g.add_node("r").unwrap();
    let right = g.commit("right");
    let moved = index.at(&left).unwrap();
    assert!(matches!(
        moved.at(&right).unwrap_err(),
        Error::NotDescendant { .. }
    ));
    assert!(matches!(
        moved.at(&base).unwrap_err(),
        Error::NotDescendant { .. }
    ));
    // The failed calls left the index usable.
    assert_eq!(moved.at(&left).unwrap().edges(), index.edges());
    let other = {
        let mut o = Graph::undirected();
        o.add_nodes(["a", "b"]).unwrap();
        o.commit("")
    };
    assert_eq!(index.at(&other).unwrap_err(), Error::UnrelatedLineage);
    let empty = spanning_forest(&Graph::undirected().commit("")).unwrap();
    assert_eq!((empty.edge_count(), empty.total_weight()), (0, 0));
    assert!(empty.edges().is_empty());
    // Policies are inherited and can be switched in O(1).
    assert_eq!(index.policy(), UpdatePolicy::Conservative);
    let dynamic = index.with_policy(UpdatePolicy::Dynamic);
    assert_eq!(dynamic.policy(), UpdatePolicy::Dynamic);
    assert_eq!(dynamic.at(&right).unwrap().policy(), UpdatePolicy::Dynamic);
}

#[test]
fn maximum_weights_and_large_totals_stay_exact() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([
        ("a", "b", u64::MAX),
        ("b", "c", u64::MAX),
        ("c", "d", u64::MAX - 1),
    ])
    .unwrap();
    let index = SpanningForest::build_with(&g.commit(""), UpdatePolicy::Dynamic).unwrap();
    let total = 2 * u128::from(u64::MAX) + u128::from(u64::MAX - 1);
    assert_eq!(index.total_weight(), total);
    g.add_edge("a", "c", u64::MAX).unwrap();
    g.set_weight("c", "d", u64::MAX).unwrap();
    let next = index.at(&g.commit("")).unwrap();
    assert_eq!(next.total_weight(), 3 * u128::from(u64::MAX));
    // a-c ties with b-c on weight and comes first in the ID order: it replaces b-c.
    assert!(next.in_forest("a", "c").unwrap() && !next.in_forest("b", "c").unwrap());
    assert_eq!(
        next.edges(),
        minimum_spanning_forest(next.snapshot()).unwrap()
    );
}

#[test]
fn indexes_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SpanningForest>();
}

#[test]
fn hanging_up_a_tree_is_not_counted_as_a_step() {
    // A star from isolated nodes. The first join reads two root links, every later one the link
    // of the center twice and that of the new leaf. Each sets one link without reversing any.
    for (n, steps) in [(2, 2), (1_026, 3_074)] {
        let ids: Vec<String> = (0..n).map(|i| format!("{i:04}")).collect();
        let mut g = Graph::undirected();
        g.add_nodes(&ids).unwrap();
        let index = spanning_forest(&g.commit("isolated")).unwrap();
        g.add_edges(ids[1..].iter().map(|y| (ids[0].as_str(), y.as_str(), 1)))
            .unwrap();
        let star = g.commit("star");
        let moved = index.at(&star).unwrap();
        let s = moved.stats();
        assert_eq!((s.mode, s.tree_steps), (UpdateMode::Incremental, steps));
        assert_eq!(moved.edges(), minimum_spanning_forest(&star).unwrap());
    }
}

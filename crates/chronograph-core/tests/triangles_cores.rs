//! Triangle counts, clustering coefficients and core numbers maintained across versions,
//! checked against brute-force triple enumeration and the definition of k-cores on a map model.

mod common;

use chronograph_core::{
    CoreNumbers, Error, Graph, Snapshot, Triangles, UpdateMode, UpdatePolicy, core_numbers,
    triangles,
};
use common::{Model, Rng};

fn check_triangles(model: &Model, index: &Triangles, ctx: &str) {
    let (total, per) = model.triangles();
    assert_eq!(index.triangle_count(), total, "{ctx}: total");
    let mut sum = 0.0;
    let mut triples = 0u64;
    for (n, &t) in &per {
        assert_eq!(index.triangles(n).unwrap(), t, "{ctx}: {n}");
        let d = model.simple_neighbors(n).len() as u64;
        let expected = if d < 2 {
            0.0
        } else {
            (2 * t) as f64 / (d * (d - 1)) as f64
        };
        assert_eq!(
            index.clustering(n).unwrap(),
            expected,
            "{ctx}: clustering {n}"
        );
        sum += expected;
        triples += d * d.saturating_sub(1) / 2;
    }
    let average = if per.is_empty() {
        0.0
    } else {
        sum / per.len() as f64
    };
    assert!(
        (index.average_clustering() - average).abs() < 1e-12,
        "{ctx}"
    );
    let transitivity = if triples == 0 {
        0.0
    } else {
        (3 * total) as f64 / triples as f64
    };
    assert_eq!(index.transitivity(), transitivity, "{ctx}: transitivity");
    let listed: Vec<(String, u64)> = index
        .node_triangles()
        .into_iter()
        .map(|(n, t)| (n.to_string(), t))
        .collect();
    assert_eq!(listed, per.into_iter().collect::<Vec<_>>(), "{ctx}");
}

fn check_cores(model: &Model, index: &CoreNumbers, ctx: &str) {
    let expected = model.core_numbers();
    let listed: Vec<(String, u32)> = index
        .core_numbers()
        .into_iter()
        .map(|(n, c)| (n.to_string(), c))
        .collect();
    assert_eq!(
        listed,
        expected.clone().into_iter().collect::<Vec<_>>(),
        "{ctx}"
    );
    let degeneracy = expected.values().copied().max().unwrap_or(0);
    assert_eq!(index.degeneracy(), degeneracy, "{ctx}: degeneracy");
    for k in 0..=degeneracy + 1 {
        let members: Vec<String> = expected
            .iter()
            .filter(|(_, c)| **c >= k)
            .map(|(n, _)| n.clone())
            .collect();
        let got: Vec<String> = index.k_core(k).iter().map(|s| s.to_string()).collect();
        assert_eq!(got, members, "{ctx}: {k}-core");
        assert_eq!(index.k_core_size(k), members.len(), "{ctx}: {k}-core size");
    }
    for (n, c) in &expected {
        assert_eq!(index.core_number(n).unwrap(), *c, "{ctx}: {n}");
    }
}

fn undirected(edges: &[(&str, &str)]) -> Graph {
    let mut g = Graph::undirected();
    for (u, v) in edges {
        for n in [u, v] {
            if !g.has_node(n) {
                g.add_node(n).unwrap();
            }
        }
        g.add_edge(u, v, 1).unwrap();
    }
    g
}

#[test]
fn triangles_follow_insertions_and_removals() {
    let mut g = undirected(&[("a", "b"), ("b", "c"), ("c", "a"), ("c", "d")]);
    let v1 = Triangles::build_with(&g.commit("one"), UpdatePolicy::Dynamic).unwrap();
    assert_eq!(v1.triangle_count(), 1);
    assert_eq!(v1.clustering("c").unwrap(), 1.0 / 3.0);
    assert_eq!(v1.clustering("d").unwrap(), 0.0);
    g.add_edges([("a", "d", 1), ("b", "d", 1)]).unwrap();
    let v2 = v1.at(&g.commit("complete")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    assert_eq!((v2.triangle_count(), v2.triangles("a").unwrap()), (4, 3));
    assert_eq!(v2.transitivity(), 1.0);
    assert_eq!(v2.stats().changed_triangles, 3);
    g.remove_node("d").unwrap();
    let v3 = v2.at(&g.commit("without d")).unwrap();
    assert_eq!(v3.mode(), UpdateMode::Incremental);
    assert_eq!(v3.triangle_count(), 1);
    assert_eq!(v3.stats().removed_edges, 3);
    // Self-loops never form triangles and do not count as neighbors.
    g.add_edge("a", "a", 0).unwrap();
    let v4 = v3.at(&g.commit("loop")).unwrap();
    assert_eq!((v4.triangle_count(), v4.clustering("a").unwrap()), (1, 1.0));
    // The conservative policy rebuilds on removals.
    let conservative = v1.with_policy(UpdatePolicy::Conservative);
    let rebuilt = conservative.at(&v3.snapshot().clone()).unwrap();
    assert_eq!(rebuilt.mode(), UpdateMode::Rebuild);
    assert_eq!(rebuilt.triangle_count(), 1);
}

#[test]
fn large_removal_batches_rebuild_triangles_with_a_reason() {
    let names: Vec<String> = (0..60).map(|i| format!("k{i:02}")).collect();
    let mut g = Graph::undirected();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    for i in 0..60 {
        for j in i + 1..60 {
            g.add_edge(&names[i], &names[j], 1).unwrap();
        }
    }
    let base = Triangles::build_with(&g.commit("K60"), UpdatePolicy::Dynamic).unwrap();
    assert_eq!(base.triangle_count(), 60 * 59 * 58 / 6);
    for i in 0..30 {
        for j in i + 1..30 {
            g.remove_edge(&names[i], &names[j]).unwrap();
        }
    }
    let next = base.at(&g.commit("thin out")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild);
    let reason = next.stats().reason.clone().unwrap();
    assert!(reason.contains("twice the graph"), "{reason}");
    // C(60,3) minus the triangles with two or three nodes among the first 30.
    let lost = 30 * 29 * 28 / 6 + (30 * 29 / 2) * 30;
    assert_eq!(next.triangle_count(), 60 * 59 * 58 / 6 - lost);
}

#[test]
fn builds_intersect_only_forward_lists() {
    // A star has no triangles; every leaf points to the hub, which has no forward neighbor,
    // so a build reads each adjacency entry once instead of the hub's list once per leaf.
    for leaves in [100usize, 200, 1000] {
        let mut g = Graph::undirected();
        let ids: Vec<String> = (0..leaves).map(|i| format!("l{i:04}")).collect();
        g.add_node("hub").unwrap();
        g.add_nodes(&ids).unwrap();
        for leaf in &ids {
            g.add_edge("hub", leaf, 1).unwrap();
        }
        let star = triangles(&g.commit("star")).unwrap();
        assert_eq!(star.triangle_count(), 0);
        assert_eq!(star.stats().scanned_edges, 2 * leaves as u64);
    }
    // Joining some leaves in pairs (and a self-loop on the hub) makes a fan of triangles; a
    // build and a conservative rebuild after a removal still take a linear pass plus forward
    // lists of at most two entries, and match the enumeration of all triples.
    let mut g = Graph::undirected();
    let mut model = Model::new(false);
    let ids: Vec<String> = (0..100).map(|i| format!("l{i:04}")).collect();
    g.add_node("hub").unwrap();
    g.add_nodes(&ids).unwrap();
    model.nodes.extend(ids.iter().cloned());
    model.nodes.insert("hub".into());
    let mut edges: Vec<(&str, &str)> = ids.iter().map(|l| ("hub", l.as_str())).collect();
    edges.extend(
        ids.windows(2)
            .step_by(3)
            .map(|p| (p[0].as_str(), p[1].as_str())),
    );
    edges.push(("hub", "hub"));
    for (u, v) in edges {
        g.add_edge(u, v, 1).unwrap();
        model.edges.insert(model.key(u, v), 1);
    }
    let fan = g.commit("fan");
    let m = fan.edge_count() as u64;
    let built = triangles(&fan).unwrap();
    check_triangles(&model, &built, "fan");
    assert!(built.stats().scanned_edges <= 4 * m, "{:?}", built.stats());
    g.remove_edge(&ids[0], &ids[1]).unwrap();
    model.edges.remove(&model.key(&ids[0], &ids[1]));
    let rebuilt = built.at(&g.commit("thinner")).unwrap();
    assert_eq!(rebuilt.mode(), UpdateMode::Rebuild);
    check_triangles(&model, &rebuilt, "rebuilt fan");
    assert!(
        rebuilt.stats().scanned_edges <= 4 * m,
        "{:?}",
        rebuilt.stats()
    );
}

#[test]
fn core_updates_do_not_count_lists_their_budget_rejects() {
    // Removing the hub of a 1,000-leaf star: each removed edge reads the hub's list, and the
    // fifth read would exceed the budget of max(4096, bound + 2m) entries. That list is not
    // read, so it is not counted either; the rebuild that follows scans nothing (no edges).
    let leaves: Vec<String> = (0..1000).map(|i| format!("l{i:04}")).collect();
    let mut g = Graph::undirected();
    g.add_node("hub").unwrap();
    g.add_nodes(&leaves).unwrap();
    for leaf in &leaves {
        g.add_edge("hub", leaf, 1).unwrap();
    }
    let index = CoreNumbers::build_with(&g.commit("star"), UpdatePolicy::Dynamic).unwrap();
    g.remove_node("hub").unwrap();
    let target = g.commit("no hub");
    let moved = index.at(&target).unwrap();
    let s = moved.stats();
    assert_eq!(s.mode, UpdateMode::Rebuild);
    assert!(
        s.reason.as_deref().unwrap_or("").contains("exceeded"),
        "{s:?}"
    );
    assert!(
        s.scanned_edges <= 4096 && s.scanned_edges + 1000 > 4096,
        "{s:?}"
    );
    assert_eq!(
        moved.core_numbers(),
        core_numbers(&target).unwrap().core_numbers()
    );
}

#[test]
fn core_numbers_follow_insertions_and_removals() {
    let mut g = undirected(&[("a", "b"), ("b", "c"), ("c", "a"), ("c", "d")]);
    let v1 = CoreNumbers::build_with(&g.commit("triangle"), UpdatePolicy::Dynamic).unwrap();
    assert_eq!(
        (v1.core_number("a").unwrap(), v1.core_number("d").unwrap()),
        (2, 1)
    );
    g.add_edges([("d", "a", 1), ("d", "b", 1)]).unwrap();
    let v2 = v1.at(&g.commit("K4")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    assert_eq!(v2.degeneracy(), 3);
    assert_eq!(v2.stats().promoted, 5, "{:?}", v2.stats());
    g.remove_edge("a", "b").unwrap();
    let v3 = v2.at(&g.commit("K4 minus an edge")).unwrap();
    assert_eq!(v3.mode(), UpdateMode::Incremental);
    assert_eq!(v3.degeneracy(), 2);
    assert_eq!(v3.stats().demoted, 4);
    g.add_node("e").unwrap();
    g.add_edge("e", "e", 0).unwrap();
    let v4 = v3.at(&g.commit("isolated with a loop")).unwrap();
    assert_eq!(v4.core_number("e").unwrap(), 0);
    assert_eq!(v4.k_core_size(0), 5);
    assert_eq!(v4.k_core_size(2), 4);
    let conservative = core_numbers(v2.snapshot()).unwrap();
    assert_eq!(
        conservative.at(v3.snapshot()).unwrap().mode(),
        UpdateMode::Rebuild
    );
}

#[test]
fn flat_core_structures_update_incrementally() {
    // K(5, 40): every node has core number 5. A path among the 40-side nodes lifts the 5-side
    // and the path's nodes to core number 6; the k-order keeps each insertion local.
    let mut g = Graph::undirected();
    let a: Vec<String> = (0..5).map(|i| format!("a{i}")).collect();
    let b: Vec<String> = (0..40).map(|i| format!("b{i:02}")).collect();
    g.add_nodes(a.iter().chain(&b).map(String::as_str)).unwrap();
    for x in &a {
        for y in &b {
            g.add_edge(x, y, 1).unwrap();
        }
    }
    let base = CoreNumbers::build(&g.commit("K(5,40)")).unwrap();
    assert_eq!(base.degeneracy(), 5);
    for i in 0..30 {
        g.add_edge(&b[i], &b[i + 1], 1).unwrap();
    }
    let next = base.at(&g.commit("path among b")).unwrap();
    let s = next.stats();
    assert_eq!(next.mode(), UpdateMode::Incremental, "{s:?}");
    // The a-side plus the path's 31 nodes now form a 6-core.
    assert_eq!(next.degeneracy(), 6);
    assert_eq!(next.k_core_size(6), 5 + 31);
    assert_eq!(s.promoted, 5 + 31, "{s:?}");
    assert_eq!(
        next.core_numbers(),
        CoreNumbers::build(&g.commit("")).unwrap().core_numbers()
    );
}

#[test]
fn dense_batches_rebuild_with_a_reason() {
    // Completing K_30 in one commit raises core numbers 870 times, each scanning a growing
    // neighborhood: the batch exceeds the work budget (the size of the graph) and rebuilds.
    let mut g = Graph::undirected();
    let ids: Vec<String> = (0..30).map(|i| format!("n{i:02}")).collect();
    g.add_nodes(ids.iter().map(String::as_str)).unwrap();
    let base = CoreNumbers::build(&g.commit("isolated")).unwrap();
    for (i, x) in ids.iter().enumerate() {
        for y in &ids[i + 1..] {
            g.add_edge(x, y, 1).unwrap();
        }
    }
    let next = base.at(&g.commit("complete")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Rebuild, "{:?}", next.stats());
    let reason = next.stats().reason.clone().unwrap();
    assert!(
        reason.contains("exceeded the size of the graph"),
        "{reason}"
    );
    assert_eq!(next.degeneracy(), 29);
}

#[test]
fn directed_graphs_and_lineage_errors_are_rejected() {
    let mut d = Graph::directed();
    d.add_node("a").unwrap();
    let snap = d.commit("");
    assert_eq!(triangles(&snap).unwrap_err(), Error::RequiresUndirected);
    assert_eq!(core_numbers(&snap).unwrap_err(), Error::RequiresUndirected);
    let mut g = undirected(&[("a", "b")]);
    let base = g.commit("base");
    let t = triangles(&base).unwrap();
    let c = core_numbers(&base).unwrap();
    assert!(matches!(
        t.triangles("x").unwrap_err(),
        Error::NodeNotFound(_)
    ));
    assert!(matches!(
        t.clustering("x").unwrap_err(),
        Error::NodeNotFound(_)
    ));
    assert!(matches!(
        c.core_number("x").unwrap_err(),
        Error::NodeNotFound(_)
    ));
    let mut sibling = base.branch();
    sibling.add_node("s").unwrap();
    let left = sibling.commit("left");
    g.add_node("r").unwrap();
    let right = g.commit("right");
    assert!(matches!(
        t.at(&left).unwrap().at(&right).unwrap_err(),
        Error::NotDescendant { .. }
    ));
    assert!(matches!(
        c.at(&right).unwrap().at(&left).unwrap_err(),
        Error::NotDescendant { .. }
    ));
    let other = undirected(&[("a", "b")]).commit("");
    assert_eq!(t.at(&other).unwrap_err(), Error::UnrelatedLineage);
    assert_eq!(c.at(&other).unwrap_err(), Error::UnrelatedLineage);
    let empty = Graph::undirected().commit("");
    let t0 = triangles(&empty).unwrap();
    assert_eq!(
        (
            t0.average_clustering(),
            t0.transitivity(),
            t0.triangle_count()
        ),
        (0.0, 0.0, 0)
    );
    assert_eq!(core_numbers(&empty).unwrap().degeneracy(), 0);
}

fn random_edit(rng: &mut Rng, g: &mut Graph, model: &mut Model, next_id: &mut usize) {
    let nodes: Vec<String> = model.nodes.iter().cloned().collect();
    match rng.below(10) {
        0 => {
            let id = format!("n{next_id:03}");
            *next_id += 1;
            g.add_node(&id).unwrap();
            model.nodes.insert(id);
        }
        1 if nodes.len() > 2 => {
            let id = rng.pick(&nodes).clone();
            g.remove_node(&id).unwrap();
            model.nodes.remove(&id);
            model.edges.retain(|(u, v), _| u != &id && v != &id);
        }
        2..=4 if !model.edges.is_empty() => {
            let keys: Vec<(String, String)> = model.edges.keys().cloned().collect();
            let (u, v) = rng.pick(&keys).clone();
            g.remove_edge(&u, &v).unwrap();
            model.edges.remove(&(u, v));
        }
        _ if !nodes.is_empty() => {
            let u = rng.pick(&nodes).clone();
            let v = rng.pick(&nodes).clone();
            let k = model.key(&u, &v);
            if let std::collections::btree_map::Entry::Vacant(slot) = model.edges.entry(k) {
                g.add_edge(&u, &v, 1).unwrap();
                slot.insert(1);
            }
        }
        _ => {}
    }
}

#[test]
fn random_histories_match_the_definitions_under_both_policies() {
    let mut totals = [0u64; 6];
    for seed in 0..60u64 {
        let mut rng = Rng::new(0x7C0E + seed);
        let mut model = common::random_model(&mut rng, false, 14, 34, 1);
        let mut g = model.build();
        let base = g.commit("base");
        let mut t = [
            Triangles::build(&base).unwrap(),
            Triangles::build_with(&base, UpdatePolicy::Dynamic).unwrap(),
        ];
        let mut c = [
            CoreNumbers::build(&base).unwrap(),
            CoreNumbers::build_with(&base, UpdatePolicy::Dynamic).unwrap(),
        ];
        let mut history: Vec<Snapshot> = vec![base];
        let mut next_id = 0;
        for step in 0..20 {
            for _ in 0..1 + rng.below(3) {
                random_edit(&mut rng, &mut g, &mut model, &mut next_id);
            }
            let snap = g.commit(&format!("step {step}"));
            for (i, policy) in ["conservative", "dynamic"].into_iter().enumerate() {
                let ctx = format!("seed {seed} step {step} {policy}");
                t[i] = t[i].at(&snap).unwrap();
                c[i] = c[i].at(&snap).unwrap();
                check_triangles(&model, &t[i], &ctx);
                check_cores(&model, &c[i], &ctx);
            }
            let old = &history[rng.below(history.len() as u64) as usize];
            let jump_t = Triangles::build_with(old, UpdatePolicy::Dynamic)
                .unwrap()
                .at(&snap)
                .unwrap();
            let jump_c = CoreNumbers::build_with(old, UpdatePolicy::Dynamic)
                .unwrap()
                .at(&snap)
                .unwrap();
            check_triangles(&model, &jump_t, &format!("seed {seed} step {step} jump"));
            check_cores(&model, &jump_c, &format!("seed {seed} step {step} jump"));
            let (ts, cs) = (t[1].stats(), c[1].stats());
            totals[0] += u64::from(t[1].mode() == UpdateMode::Incremental);
            totals[1] += u64::from(c[1].mode() == UpdateMode::Incremental);
            totals[2] += ts.changed_triangles;
            totals[3] += cs.promoted;
            totals[4] += cs.demoted;
            totals[5] += ts.removed_edges;
            history.push(snap);
        }
    }
    assert!(totals.iter().all(|&x| x > 50), "{totals:?}");
}

#[test]
fn triangle_updates_leave_a_list_beyond_the_budget_unread() {
    // A clique on 21 isolated nodes: every insertion walks a list of 20 entries, and 204 of them
    // fit in the budget of 4096.
    let ids: Vec<String> = (0..21).map(|i| i.to_string()).collect();
    let mut g = Graph::undirected();
    g.add_nodes(&ids).unwrap();
    let index = triangles(&g.commit("isolated")).unwrap();
    for (i, u) in ids.iter().enumerate() {
        for v in &ids[i + 1..] {
            g.add_edge(u, v, 1).unwrap();
        }
    }
    let target = g.commit("clique");
    let moved = index.at(&target).unwrap();
    let attempt = |moved: &Triangles, target: &Snapshot| {
        moved.stats().scanned_edges - triangles(target).unwrap().stats().scanned_edges
    };
    assert_eq!(
        (moved.mode(), moved.triangle_count()),
        (UpdateMode::Rebuild, 1330)
    );
    assert_eq!(
        (moved.stats().inserted_edges, attempt(&moved, &target)),
        (204, 4080)
    );

    // Two hubs that share 4,100 leaves, then nothing: the first removed edge joins the hubs,
    // whose lists are longer than the budget of the empty target.
    let leaves: Vec<String> = (0..4_100).map(|i| format!("n{i:04}")).collect();
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_nodes(&leaves).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    g.add_edges(
        leaves
            .iter()
            .flat_map(|x| [("a", x.as_str(), 1), ("b", x.as_str(), 1)]),
    )
    .unwrap();
    let index = Triangles::build_with(&g.commit("hubs"), UpdatePolicy::Dynamic).unwrap();
    assert_eq!(index.triangle_count(), 4_100);
    g.remove_nodes(["a", "b"]).unwrap();
    g.remove_nodes(&leaves).unwrap();
    let target = g.commit("empty");
    let moved = index.at(&target).unwrap();
    assert_eq!(
        (moved.mode(), moved.triangle_count()),
        (UpdateMode::Rebuild, 0)
    );
    assert_eq!(
        (moved.stats().removed_edges, attempt(&moved, &target)),
        (0, 0)
    );
}

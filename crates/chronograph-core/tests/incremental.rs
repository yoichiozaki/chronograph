//! Incremental PageRank and local measures against recomputation along random histories.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use chronograph_core::{
    Error, Graph, LocalIndex, PageRankIndex, PageRankOptions, Snapshot, UpdateMode, Value, pagerank,
};
use common::Rng;

/// A random branching history: every version branches from a random earlier one.
fn history(seed: u64, directed: bool, versions: usize) -> Vec<Snapshot> {
    let mut rng = Rng::new(seed);
    let ids: Vec<String> = (0..12).map(|i| format!("n{i:02}")).collect();
    let mut g = Graph::new(directed);
    g.add_nodes(&ids[..6]).unwrap();
    let mut out = vec![g.commit("root")];
    for i in 0..versions {
        let mut w = out[rng.below(out.len() as u64) as usize].branch();
        for _ in 0..1 + rng.below(4) {
            let (u, v) = (rng.pick(&ids), rng.pick(&ids));
            let _ = match rng.below(7) {
                0 => w.add_node(u),
                1 => w.remove_node(u),
                2 | 3 => w.add_edge(u, v, 1 + rng.below(3)),
                4 => w.remove_edge(u, v),
                5 => w.set_weight(u, v, rng.below(5)),
                _ => w.set_node_attr(u, "w", rng.below(4) as i64),
            };
        }
        out.push(w.commit(&format!("v{i}")));
    }
    out
}

fn exact(s: &Snapshot, damping: f64) -> BTreeMap<String, f64> {
    let pr = pagerank(
        s,
        PageRankOptions::new()
            .with_damping(damping)
            .with_tolerance(0.0)
            .with_max_iterations(3000),
    )
    .unwrap();
    pr.scores()
        .iter()
        .map(|(id, x)| (id.to_string(), *x))
        .collect()
}

fn l1(index: &PageRankIndex, reference: &BTreeMap<String, f64>) -> f64 {
    let got: BTreeMap<String, f64> = index
        .scores()
        .into_iter()
        .map(|(id, x)| (id.to_string(), x))
        .collect();
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        reference.keys().collect::<Vec<_>>()
    );
    got.iter().map(|(k, x)| (x - reference[k]).abs()).sum()
}

/// PageRank by Gaussian elimination with partial pivoting, the reference for damping factors
/// close to 1 where power iteration converges too slowly (accurate to about `1e-16 / (1 − d)`).
fn solved(s: &Snapshot, damping: f64) -> BTreeMap<String, f64> {
    let ids: Vec<String> = s.nodes().iter().map(|x| x.to_string()).collect();
    let n = ids.len();
    let at: BTreeMap<&str, usize> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    // (I − d·Pᵀ)·π = (1 − d)/n, where column j holds the walk leaving node j.
    let mut a = vec![vec![0.0; n + 1]; n];
    for (i, row) in a.iter_mut().enumerate() {
        row[i] = 1.0;
        row[n] = (1.0 - damping) / n as f64;
    }
    for (j, u) in ids.iter().enumerate() {
        let out = s.neighbors(u).unwrap();
        if out.is_empty() {
            for row in a.iter_mut() {
                row[j] -= damping / n as f64;
            }
        } else {
            for (v, _) in &out {
                a[at[&**v]][j] -= damping / out.len() as f64;
            }
        }
    }
    for col in 0..n {
        let pivot = (col..n)
            .max_by(|&x, &y| a[x][col].abs().total_cmp(&a[y][col].abs()))
            .unwrap();
        a.swap(col, pivot);
        let pivot_row = a[col].clone();
        for (i, row) in a.iter_mut().enumerate() {
            let f = row[col] / pivot_row[col];
            if i != col && f != 0.0 {
                for (x, p) in row.iter_mut().zip(&pivot_row).skip(col) {
                    *x -= f * p;
                }
            }
        }
    }
    ids.iter()
        .enumerate()
        .map(|(i, id)| (id.clone(), a[i][n] / a[i][i]))
        .collect()
}

#[test]
fn pagerank_index_stays_within_tolerance_along_histories() {
    let tolerance = 1e-9;
    let mut incremental = 0;
    for seed in 0..24 {
        for damping in [0.85, 0.5] {
            let versions = history(seed, seed % 2 == 0, 30);
            let mut index = PageRankIndex::build(&versions[0], damping, tolerance).unwrap();
            let mut rng = Rng::new(seed + 99);
            for _ in 0..40 {
                let target = &versions[rng.below(versions.len() as u64) as usize];
                index = index.at(target).unwrap();
                if index.mode() == UpdateMode::Incremental {
                    incremental += 1;
                }
                assert!(index.error_bound() <= tolerance * 1.000_001, "{index:?}");
                let distance = l1(&index, &exact(target, damping));
                assert!(
                    distance <= tolerance + 1e-12,
                    "seed {seed} damping {damping}: L1 distance {distance}"
                );
            }
        }
    }
    assert!(incremental > 1000, "{incremental}");
}

#[test]
fn pagerank_updates_are_local() {
    let mut rng = Rng::new(7);
    let n = 3000;
    let ids: Vec<String> = (0..n).map(|i| format!("v{i:05}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(&ids).unwrap();
    for _ in 0..4 * n {
        let (u, v) = (rng.pick(&ids), rng.pick(&ids));
        let _ = g.add_edge(u, v, 1);
    }
    let base = g.commit("base");
    let index = PageRankIndex::build(&base, 0.85, 1e-4).unwrap();
    assert_eq!(index.mode(), UpdateMode::Build);
    let build_pushes = index.stats().pushes;
    let mut w = base.branch();
    w.add_edge("v00001", "v00002", 1).ok();
    w.add_node("newcomer").unwrap();
    w.add_edge("newcomer", "v00003", 1).unwrap();
    let next = w.commit("small change");
    let updated = index.at(&next).unwrap();
    assert_eq!(updated.mode(), UpdateMode::Incremental);
    let stats = updated.stats();
    // The new node and, if the arc is new, v00001 and its old and new out-neighbors, whose
    // residual the row change moved.
    let out = |s: &Snapshot| -> BTreeSet<String> {
        let around = s.neighbors("v00001").unwrap();
        around.into_iter().map(|(v, _)| v.to_string()).collect()
    };
    let mut direct: BTreeSet<String> = ["newcomer".to_string()].into();
    if out(&base) != out(&next) {
        direct.insert("v00001".into());
        direct.extend(out(&base).into_iter().chain(out(&next)));
    }
    assert_eq!(stats.touched_nodes, direct.len(), "{stats:?}");
    // A small change costs a fraction of a build (every score moves a little, so the work
    // grows as the tolerance shrinks).
    assert!(
        stats.pushes < build_pushes / 2 && !stats.cleanup,
        "update {stats:?} vs build {build_pushes}"
    );
    assert!(l1(&updated, &exact(&next, 0.85)) <= 1e-4 + 1e-12);
    // Errors and degenerate versions.
    assert!(matches!(
        PageRankIndex::build(&base, 1.0, 1e-6),
        Err(Error::InvalidArgument(_))
    ));
    assert!(matches!(
        PageRankIndex::build(&base, 0.85, 0.0),
        Err(Error::InvalidArgument(_))
    ));
    let empty = Graph::directed().commit("");
    assert!(
        PageRankIndex::build(&empty, 0.85, 1e-6)
            .unwrap()
            .scores()
            .is_empty()
    );
    assert!(matches!(updated.at(&empty), Err(Error::UnrelatedLineage)));
}

/// Asserts that `index` is within its certificate of `reference` and the certificate within the
/// tolerance; `slack` covers the reference's own error.
fn assert_certified(index: &PageRankIndex, reference: &BTreeMap<String, f64>, slack: f64) {
    let (bound, distance) = (index.error_bound(), l1(index, reference));
    assert!(
        bound <= index.tolerance() && distance <= bound + slack,
        "damping {}: L1 distance {distance}, bound {bound}, {:?} {:?}",
        index.damping(),
        index.mode(),
        index.stats()
    );
}

#[test]
fn pagerank_certificate_covers_updates_near_unit_damping() {
    // One node: deleting its self-loop leaves the walk unchanged (a dangling node spreads to
    // itself), so the score stays exactly 1. The update moves all the mass at once, which an
    // estimate rescaled by a factor computed with cancellation got wrong by 10% while
    // certifying a zero error.
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    g.add_edge("a", "a", 1).unwrap();
    let looped = g.commit("loop");
    g.remove_edge("a", "a").unwrap();
    let bare = g.commit("no loop");
    let one: BTreeMap<String, f64> = [("a".to_string(), 1.0)].into();
    for damping in [0.5, 0.85, 0.99, 0.9999, 0.999_999, 0.999_999_99] {
        let index = PageRankIndex::build(&looped, damping, 1e-6).unwrap();
        assert_certified(&index, &one, 4.0 * f64::EPSILON);
        let moved = index.at(&bare).unwrap();
        assert_eq!(moved.mode(), UpdateMode::Incremental);
        assert_certified(&moved, &one, 4.0 * f64::EPSILON);
        assert_certified(&moved.at(&looped).unwrap(), &one, 4.0 * f64::EPSILON);
    }
    // Random small histories against an exact solve.
    for seed in 0..6 {
        let versions = history(900 + seed, seed % 2 == 0, 12);
        for damping in [0.95, 0.995] {
            let mut index = PageRankIndex::build(&versions[0], damping, 1e-8).unwrap();
            let mut rng = Rng::new(seed);
            for _ in 0..12 {
                let target = &versions[rng.below(versions.len() as u64) as usize];
                index = index.at(target).unwrap();
                assert_certified(&index, &solved(target, damping), 1e-12);
            }
        }
    }
}

#[test]
fn pagerank_cleanup_keeps_progress_with_a_dangling_node() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let s = g.commit("pair and isolate");
    for (d, tolerance) in [(0.95, 1e-13), (0.99, 1e-12), (0.999, 1e-10)] {
        // Only teleportation and c's own dangling share reach c; a and b split the rest.
        let c = (1.0 - d) / (3.0 - d);
        let pair = (1.0 - c) / 2.0;
        let exact = [("a".into(), pair), ("b".into(), pair), ("c".into(), c)].into();
        let index = PageRankIndex::build(&s, d, tolerance).unwrap();
        assert_certified(&index, &exact, 4.0 * f64::EPSILON);
    }
}

#[test]
fn pagerank_index_ends_promptly_near_unit_damping() {
    let damping = 1.0 - 2f64.powi(-40);
    // a → b and a self-loop on b: the self-loop is pushed in closed form, so the build takes
    // a few pushes instead of about 10¹³ and finds ((1 − d)/2, (1 + d)/2).
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "b", 1)]).unwrap();
    let pair = g.commit("pair");
    // b → c → b instead: a recurrent component of two nodes. Each round only loses a factor d,
    // and the rounding errors, amplified by 1/(1 − d) ≈ 10¹², exceed the tolerance after a few
    // pushes: a prompt convergence error.
    g.remove_edge("b", "b").unwrap();
    g.add_node("c").unwrap();
    g.add_edges([("b", "c", 1), ("c", "b", 1)]).unwrap();
    let cycle = g.commit("cycle");
    let (p, c) = (pair.clone(), cycle.clone());
    let (pair_index, cycle_build, cycle_move) = finishes_within(60, move || {
        let index = PageRankIndex::build(&p, damping, 1e-6).unwrap();
        let built = PageRankIndex::build(&c, damping, 1e-6).map(|i| i.stats());
        let moved = index.at(&c).map(|i| i.stats());
        (index, built, moved)
    });
    let exact: BTreeMap<String, f64> = [
        ("a".to_string(), (1.0 - damping) / 2.0),
        ("b".to_string(), (1.0 + damping) / 2.0),
    ]
    .into();
    assert_certified(&pair_index, &exact, 4.0 * f64::EPSILON);
    assert!(pair_index.stats().pushes <= 4, "{:?}", pair_index.stats());
    assert!(
        matches!(cycle_build, Err(Error::NoConvergence(_))),
        "{cycle_build:?}"
    );
    assert!(
        matches!(cycle_move, Err(Error::NoConvergence(_))),
        "{cycle_move:?}"
    );
    // The same cycle at damping factors whose rounding the tolerance absorbs.
    for damping in [0.999, 0.9999] {
        let index = PageRankIndex::build(&cycle, damping, 1e-6).unwrap();
        assert_certified(&index, &solved(&cycle, damping), 1e-9);
        let moved = PageRankIndex::build(&pair, damping, 1e-6)
            .unwrap()
            .at(&cycle)
            .unwrap();
        assert_eq!(moved.mode(), UpdateMode::Incremental);
        assert_certified(&moved, &solved(&cycle, damping), 1e-9);
    }
}

/// Scores (as bits), error bound (as bits), mode and stats of an index, for exact comparisons.
type Fingerprint = (Vec<(String, u64)>, u64, String);

fn fingerprint(index: &PageRankIndex) -> Fingerprint {
    (
        index
            .scores()
            .into_iter()
            .map(|(id, x)| (id.to_string(), x.to_bits()))
            .collect(),
        index.error_bound().to_bits(),
        format!("{:?} {:?}", index.mode(), index.stats()),
    )
}

#[test]
fn pagerank_results_depend_only_on_the_versions() {
    // Random arcs among 40 nodes, a fifth of them dangling, then a few more arcs and a new
    // node: pushing reaches dangling nodes, so rescaling rechecks the touched nodes.
    let mut rng = Rng::new(27);
    let ids: Vec<String> = (0..40).map(|i| format!("n{i:02}")).collect();
    let mut arcs: Vec<(String, String)> = Vec::new();
    for _ in 0..90 {
        let (u, v) = (rng.pick(&ids[..32]), rng.pick(&ids));
        arcs.push((u.clone(), v.clone()));
    }
    let mut more: Vec<(String, String)> = (0..6)
        .map(|_| (rng.pick(&ids[..32]).clone(), rng.pick(&ids).clone()))
        .collect();
    more.push(("new".into(), "n01".into()));
    more.push(("n02".into(), "new".into()));
    let mut seen = Vec::new();
    for variant in 0..4u64 {
        // The same versions, inserted in different orders; odd variants first intern the IDs in
        // reverse order in a discarded sibling, which reverses the handle order.
        let mut g = Graph::directed();
        let root = g.commit("root");
        if variant % 2 == 1 {
            let mut sibling = root.branch();
            let reversed: Vec<&String> = ids.iter().rev().collect();
            sibling.add_nodes(reversed).unwrap();
            sibling.add_node("new").unwrap();
        }
        let mut order = Rng::new(variant);
        let (mut nodes, mut first, mut second) = (ids.clone(), arcs.clone(), more.clone());
        order.shuffle(&mut nodes);
        order.shuffle(&mut first);
        order.shuffle(&mut second);
        g.add_nodes(&nodes).unwrap();
        for (u, v) in &first {
            let _ = g.add_edge(u, v, 1);
        }
        let p = g.commit("p");
        g.add_node("new").unwrap();
        for (u, v) in &second {
            let _ = g.add_edge(u, v, 1);
        }
        let q = g.commit("q");
        let index = PageRankIndex::build(&p, 0.85, 1e-6).unwrap();
        let moved = fingerprint(&index.at(&q).unwrap());
        // Repeating the update from the same index gives the same bits and work.
        for _ in 0..16 {
            assert_eq!(fingerprint(&index.at(&q).unwrap()), moved);
        }
        seen.push((fingerprint(&index), moved));
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]));
}

#[test]
fn pagerank_seeds_new_nodes_and_changed_destinations_in_id_order() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let index = PageRankIndex::build(&g.commit("a"), 0.5, 1e-6).unwrap();
    g.add_node("z").unwrap();
    g.add_edges([("a", "a", 1), ("z", "a", 1)]).unwrap();
    let moved = index.at(&g.commit("both point to a")).unwrap();
    assert_eq!(moved.score("a"), Some(0.75));
    assert_eq!(moved.score("z"), Some(0.25));
    // First a clears its loop, then z sends another half to a.
    assert_eq!(moved.stats().pushes, 3);
}

#[test]
fn pagerank_counts_only_pushes_before_the_stall_check() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edges([("a", "a", 1), ("b", "a", 1)]).unwrap();
    let d = 0.9999999;
    let index = PageRankIndex::build(&g.commit("loop"), d, 1e-6).unwrap();
    g.remove_edge("a", "a").unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let cycle = g.commit("cycle");
    let moved = index.at(&cycle).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    let fresh = PageRankIndex::build(&cycle, d, 1e-6).unwrap();
    assert_eq!(fresh.stats().pushes, 0);
    // The second decay check stops the update before the 128th push.
    assert_eq!(moved.stats().pushes, 2 * 64 - 1);
}

#[test]
fn pagerank_preserves_estimate_bits_without_structural_changes() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "a", 1).unwrap();
    let s = g.commit("loop");
    let index = PageRankIndex::build(&s, 0.85, 1e-6).unwrap();
    let (scores, bound, _) = fingerprint(&index);
    g.set_node_attr("b", "w", 1).unwrap();
    for target in [s.without_history(), g.commit("attribute")] {
        let moved = index.at(&target).unwrap();
        assert!(moved.snapshot().same_version(&target));
        assert_eq!(moved.mode(), UpdateMode::Incremental);
        let stats = moved.stats();
        assert_eq!(
            (stats.touched_nodes, stats.pushes, stats.cleanup),
            (0, 0, false)
        );
        let (after, error, _) = fingerprint(&moved);
        assert_eq!(after, scores);
        assert_eq!(error, bound);
    }
}

#[test]
fn pagerank_counts_the_last_removed_node_on_rebuild() {
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let index = PageRankIndex::build(&g.commit("a"), 0.85, 1e-6).unwrap();
    g.remove_node("a").unwrap();
    let moved = index.at(&g.commit("empty")).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert_eq!(moved.stats().touched_nodes, 1);
}

#[test]
fn pagerank_rebuilds_report_their_reason_and_work() {
    let reason = |i: &PageRankIndex| (i.mode(), i.stats().reason);
    let mut g = Graph::directed();
    let empty = g.commit("empty");
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    let pair = g.commit("pair");
    g.add_edge("b", "a", 1).unwrap();
    let cycle = g.commit("cycle");
    let built = PageRankIndex::build(&pair, 0.85, 1e-6).unwrap();
    assert_eq!(reason(&built), (UpdateMode::Build, None));
    let moved = built.at(&cycle).unwrap();
    assert_eq!(reason(&moved), (UpdateMode::Incremental, None));
    // Versions without nodes.
    let grown = PageRankIndex::build(&empty, 0.85, 1e-6)
        .unwrap()
        .at(&pair)
        .unwrap();
    let previous = Some("the previous version has no nodes".to_string());
    assert_eq!(reason(&grown), (UpdateMode::Rebuild, previous));
    assert_eq!(grown.stats().pushes, built.stats().pushes);
    let emptied = built.at(&empty).unwrap();
    let target = Some("the target version has no nodes".to_string());
    assert_eq!(reason(&emptied), (UpdateMode::Rebuild, target));
    assert_eq!(emptied.stats().pushes, 0);
    // An abandoned attempt: at damping 1 − 2⁻⁴⁰ the thirds carried over from three isolated
    // nodes give shares whose rounding, amplified by 1/(1 − d), exceeds the tolerance even
    // after recomputing the residual; a build on the target starts from exact halves.
    let damping = 1.0 - 2f64.powi(-40);
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let three = g.commit("three");
    g.remove_node("c").unwrap();
    g.add_edges([("a", "b", 1), ("b", "b", 1)]).unwrap();
    let looped = g.commit("looped");
    let moved = PageRankIndex::build(&three, damping, 1e-6)
        .unwrap()
        .at(&looped)
        .unwrap();
    let fresh = PageRankIndex::build(&looped, damping, 1e-6).unwrap();
    let rounding = Some("the rounding errors exceeded half the tolerance".to_string());
    assert_eq!(reason(&moved), (UpdateMode::Rebuild, rounding));
    assert_eq!(moved.stats().touched_nodes, 3);
    assert!(
        moved.stats().pushes > fresh.stats().pushes,
        "{:?}",
        moved.stats()
    );
    assert_eq!(moved.scores(), fresh.scores());
}

#[test]
fn pagerank_counts_each_directly_changed_node_once() {
    let touched = |from: &Snapshot, to: &Snapshot| {
        let moved = PageRankIndex::build(from, 0.85, 1e-6)
            .unwrap()
            .at(to)
            .unwrap();
        assert_eq!(moved.mode(), UpdateMode::Incremental);
        moved.stats().touched_nodes
    };
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let s = g.commit("s");
    g.add_edge("a", "b", 1).unwrap();
    let t = g.commit("t");
    g.add_node("c").unwrap();
    g.add_edge("c", "c", 1).unwrap();
    let u = g.commit("u");
    // The row of a and the residual of b; then c, added with a self-loop, counted once.
    assert_eq!((touched(&s, &t), touched(&t, &u)), (2, 1));
    assert_eq!((touched(&t, &s), touched(&u, &t)), (2, 1));
    // A hub with 50 out-arcs gaining a 51st: its row and the residuals of all 51 leaves.
    let mut g = Graph::directed();
    let leaves: Vec<String> = (0..51).map(|i| format!("l{i:02}")).collect();
    g.add_node("hub").unwrap();
    g.add_nodes(&leaves).unwrap();
    for leaf in &leaves[..50] {
        g.add_edge("hub", leaf, 1).unwrap();
    }
    let p = g.commit("p");
    g.add_edge("hub", &leaves[50], 1).unwrap();
    let q = g.commit("q");
    assert_eq!((touched(&p, &q), touched(&q, &p)), (52, 52));
    // Weights are ignored: a reweight changes nothing directly.
    g.set_weight("hub", "l00", 7).unwrap();
    let r = g.commit("r");
    assert_eq!(touched(&q, &r), 0);
}

/// Average degree of the neighbors (direction ignored) and the sum of their "w" attributes.
fn neighborhood(s: &Snapshot, node: &str) -> Result<Value, Error> {
    let mut seen: Vec<String> = s
        .neighbors(node)?
        .into_iter()
        .chain(if s.is_directed() {
            s.predecessors(node)?
        } else {
            Vec::new()
        })
        .map(|(n, _)| n.to_string())
        .collect();
    seen.sort();
    seen.dedup();
    let mut degree_sum = 0i64;
    let mut w_sum = 0i64;
    for n in &seen {
        degree_sum += (s.out_degree(n)? + s.in_degree(n)?) as i64;
        if let Some(Value::Int(w)) = s.node_attr(n, "w")? {
            w_sum += w;
        }
    }
    Ok(Value::from(vec![
        Value::Int(seen.len() as i64),
        Value::Int(degree_sum),
        Value::Int(w_sum),
    ]))
}

/// Nodes within two hops (direction ignored), weights included.
fn two_hops(s: &Snapshot, node: &str) -> Result<Value, Error> {
    let around = |n: &str| -> Result<Vec<(String, u64)>, Error> {
        let mut out: Vec<(String, u64)> = s
            .neighbors(n)?
            .into_iter()
            .chain(if s.is_directed() {
                s.predecessors(n)?
            } else {
                Vec::new()
            })
            .map(|(m, w)| (m.to_string(), w))
            .collect();
        out.sort();
        out.dedup();
        Ok(out)
    };
    let mut reach = BTreeMap::new();
    for (a, wa) in around(node)? {
        reach.insert(a.clone(), wa);
        for (b, wb) in around(&a)? {
            reach.entry(b).or_insert(wa + wb);
        }
    }
    Ok(Value::from(
        reach
            .into_iter()
            .map(|(k, w)| Value::from(vec![Value::from(k.as_str()), Value::Int(w as i64)]))
            .collect::<Vec<_>>(),
    ))
}

#[test]
fn local_indexes_match_recomputation() {
    for seed in 0..30 {
        let versions = history(500 + seed, seed % 2 == 1, 25);
        for (radius, f) in [
            (
                1,
                neighborhood as fn(&Snapshot, &str) -> Result<Value, Error>,
            ),
            (2, two_hops),
        ] {
            let mut index = LocalIndex::build(&versions[0], radius, f).unwrap();
            let mut rng = Rng::new(seed);
            for _ in 0..30 {
                let target = &versions[rng.below(versions.len() as u64) as usize];
                index = index.at(target, f).unwrap();
                let fresh = LocalIndex::build(target, radius, f).unwrap();
                assert_eq!(
                    index.values(),
                    fresh.values(),
                    "seed {seed} radius {radius}"
                );
            }
        }
    }
}

#[test]
fn local_index_values_follow_the_rules_of_attributes_except_for_null() {
    let nested = |levels: usize| (0..levels).fold(Value::Int(1), |v, _| Value::from(vec![v]));
    let returning = |value: Value| move |_: &Snapshot, _: &str| Ok::<_, Error>(value.clone());
    let mut g = Graph::directed();
    g.add_node("a").unwrap();
    let base = g.commit("one node");
    assert!(g.set_node_attr("a", "k", nested(33)).is_err());
    g.add_node("b").unwrap();
    let next = g.commit("two nodes");
    for (value, allowed) in [(nested(32), true), (nested(33), false), (Value::Null, true)] {
        let built = LocalIndex::build(&base, 1, returning(value.clone()));
        let index = LocalIndex::build(&base, 1, returning(Value::Int(0))).unwrap();
        let moved = index.at(&next, returning(value.clone()));
        if allowed {
            assert_eq!(built.unwrap().value("a"), Some(value.clone()));
            assert_eq!(moved.unwrap().value("b"), Some(value));
        } else {
            for result in [built, moved] {
                let error = result.unwrap_err();
                assert!(matches!(&error, Error::InvalidArgument(m) if m.contains("32 levels")));
            }
        }
        // The old index still works.
        assert_eq!(index.value("a"), Some(Value::Int(0)));
        let moved = index.at(&next, returning(Value::Int(2))).unwrap();
        assert_eq!(
            (moved.value("a"), moved.value("b")),
            (Some(0.into()), Some(2.into()))
        );
    }
}

#[test]
fn local_updates_recompute_only_the_neighborhood() {
    let n = 2000;
    let ids: Vec<String> = (0..n).map(|i| format!("v{i:04}")).collect();
    let mut g = Graph::undirected();
    g.add_nodes(&ids).unwrap();
    for i in 0..n - 1 {
        g.add_edge(&ids[i], &ids[i + 1], 1).unwrap();
    }
    let base = g.commit("path");
    let mut calls = 0;
    let index = LocalIndex::build(&base, 1, |s: &Snapshot, id: &str| {
        calls += 1;
        neighborhood(s, id)
    })
    .unwrap();
    assert_eq!(calls, n);
    let mut w = base.branch();
    w.set_node_attr("v1000", "w", 5).unwrap();
    let next = w.commit("attribute");
    calls = 0;
    let updated = index
        .at(&next, |s: &Snapshot, id: &str| {
            calls += 1;
            neighborhood(s, id)
        })
        .unwrap();
    assert_eq!(calls, 3);
    assert_eq!(updated.stats().recomputed, 3);
    assert_eq!(updated.mode(), UpdateMode::Incremental);
    assert_eq!(
        updated.value("v0999"),
        Some(Value::from(vec![
            Value::Int(2),
            Value::Int(8),
            Value::Int(5)
        ]))
    );
    // The function's error aborts and leaves the old index usable.
    let failed = index.at(&next, |_: &Snapshot, _: &str| -> Result<Value, Error> {
        Err(Error::InvalidArgument("stop".into()))
    });
    assert!(failed.is_err());
    assert_eq!(
        index.value("v0999"),
        Some(Value::from(vec![
            Value::Int(2),
            Value::Int(8),
            Value::Int(0)
        ]))
    );
}

/// Runs `work` on a helper thread and fails instead of hanging when it does not finish within
/// `seconds` (the work itself takes microseconds).
fn finishes_within<T: Send + 'static>(
    seconds: u64,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    rx.recv_timeout(std::time::Duration::from_secs(seconds))
        .expect("the computation did not finish within its deadline")
}

#[test]
fn local_indexes_accept_radii_beyond_the_diameter() {
    // Two components, a - b - c and x - y, plus the isolated node z.
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "x", "y", "z"]).unwrap();
    g.add_edge("a", "b", 1).unwrap();
    g.add_edge("b", "c", 1).unwrap();
    g.add_edge("x", "y", 1).unwrap();
    let base = g.commit("base");
    let empty = g.commit("no change");
    g.set_node_attr("x", "w", 1).unwrap();
    let changed = g.commit("attribute");
    let mut lone = Graph::directed();
    lone.add_node("x").unwrap();
    let lone_base = lone.commit("one node");
    let lone_empty = lone.commit("no change");
    let (updates, lone_update) = finishes_within(60, move || {
        let index = LocalIndex::build(&base, usize::MAX, neighborhood).unwrap();
        let lone_index = LocalIndex::build(&lone_base, usize::MAX, neighborhood).unwrap();
        (
            [
                index.at(&empty, neighborhood).unwrap(),
                index.at(&changed, neighborhood).unwrap(),
            ],
            lone_index.at(&lone_empty, neighborhood).unwrap(),
        )
    });
    let [same, attribute] = updates;
    assert_eq!((same.stats().seeds, same.stats().recomputed), (0, 0));
    assert_eq!(lone_update.stats().recomputed, 0);
    // Exactly the component of the change, however large the radius.
    assert_eq!(attribute.stats().seeds, 1);
    assert_eq!(attribute.stats().recomputed, 2);
    assert_eq!(attribute.mode(), UpdateMode::Incremental);
    assert_eq!(
        attribute.values(),
        LocalIndex::build(attribute.snapshot(), usize::MAX, neighborhood)
            .unwrap()
            .values()
    );
}

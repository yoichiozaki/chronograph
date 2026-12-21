//! Incremental PageRank and local measures against recomputation along random histories.

mod common;

use std::collections::BTreeMap;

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
    assert!(stats.touched_nodes <= 4, "{stats:?}");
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
        .expect("the update kept iterating after its search frontier was exhausted")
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

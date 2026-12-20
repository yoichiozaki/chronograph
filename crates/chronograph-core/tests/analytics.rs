//! PageRank and label propagation (LDBC Graphalytics definitions) against straightforward
//! re-implementations on a map model, plus the determinism contract: equal content gives
//! bit-identical results regardless of lineage or insertion order.

mod common;

use std::collections::BTreeMap;

use chronograph_core::{Error, Graph, PageRankOptions, Snapshot, label_propagation, pagerank};
use common::{Model, Rng, random_model};

/// Power iteration written directly from the Graphalytics formula, on the model's arcs.
fn reference_pagerank(m: &Model, d: f64, iterations: u32) -> BTreeMap<String, f64> {
    let nodes: Vec<String> = m.nodes.iter().cloned().collect();
    let n = nodes.len() as f64;
    let arcs = m.arcs();
    let out: BTreeMap<&String, usize> = nodes
        .iter()
        .map(|x| (x, arcs.iter().filter(|(a, _, _)| a == x).count()))
        .collect();
    let mut pr: BTreeMap<String, f64> = nodes.iter().map(|x| (x.clone(), 1.0 / n)).collect();
    for _ in 0..iterations {
        let lost: f64 = nodes.iter().filter(|x| out[x] == 0).map(|x| pr[x]).sum();
        let mut next = BTreeMap::new();
        for v in &nodes {
            let incoming: f64 = arcs
                .iter()
                .filter(|(_, b, _)| b == v)
                .map(|(a, _, _)| pr[a] / out[a] as f64)
                .sum();
            next.insert(v.clone(), (1.0 - d) / n + d * incoming + d * lost / n);
        }
        pr = next;
    }
    pr
}

/// Synchronous label propagation written from the Graphalytics CDLP definition.
fn reference_cdlp(m: &Model, iterations: u32) -> BTreeMap<String, String> {
    let arcs = m.arcs();
    let mut label: BTreeMap<String, String> =
        m.nodes.iter().map(|x| (x.clone(), x.clone())).collect();
    for _ in 0..iterations {
        let mut next = BTreeMap::new();
        for v in &m.nodes {
            let mut counts: BTreeMap<&String, usize> = BTreeMap::new();
            for (a, b, _) in &arcs {
                if a == v {
                    *counts.entry(&label[b]).or_default() += 1;
                }
                if m.directed && b == v {
                    *counts.entry(&label[a]).or_default() += 1;
                }
            }
            let chosen = match counts.values().copied().max() {
                None => label[v].clone(),
                Some(top) => counts
                    .iter()
                    .find(|(_, c)| **c == top)
                    .map(|(l, _)| (*l).clone())
                    .unwrap(),
            };
            next.insert(v.clone(), chosen);
        }
        label = next;
    }
    label
}

#[test]
fn pagerank_matches_the_graphalytics_formula() {
    for directed in [true, false] {
        for seed in 0..80u64 {
            let mut rng = Rng::new(0x9A6E + seed);
            let n = 1 + rng.below(15) as usize;
            let m = rng.below(3 * n as u64) as usize;
            let model = random_model(&mut rng, directed, n, m, 5);
            let snap = model.build().commit("");
            let iterations = 1 + rng.below(30) as u32;
            let d = [0.0, 0.5, 0.85, 1.0][rng.below(4) as usize];
            let opts = PageRankOptions::new()
                .with_damping(d)
                .with_max_iterations(iterations)
                .with_tolerance(0.0);
            let got = pagerank(&snap, opts).unwrap();
            // A tolerance of 0 stops early only at an exact fixed point.
            assert!(got.iterations() == iterations || got.converged());
            let want = reference_pagerank(&model, d, iterations);
            let total: f64 = got.scores().iter().map(|(_, s)| s).sum();
            assert!((total - 1.0).abs() < 1e-9, "scores sum to {total}");
            for (node, score) in got.scores() {
                assert!(
                    (score - want[&**node]).abs() < 1e-12,
                    "directed {directed} seed {seed} {node}: {score} vs {}",
                    want[&**node]
                );
                assert_eq!(got.score(node), Some(*score));
            }
        }
    }
}

#[test]
fn pagerank_converges_and_validates_its_parameters() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c", "sink"]).unwrap();
    g.add_edges([
        ("a", "b", 1),
        ("b", "c", 1),
        ("c", "a", 1),
        ("c", "sink", 1),
    ])
    .unwrap();
    let snap = g.commit("");
    let pr = pagerank(&snap, PageRankOptions::new()).unwrap();
    assert!(pr.converged() && pr.iterations() < 100);
    assert_eq!(pr.score("missing"), None);
    let capped = pagerank(&snap, PageRankOptions::new().with_max_iterations(2)).unwrap();
    assert!(!capped.converged());
    for bad in [-0.1, 1.5, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            pagerank(&snap, PageRankOptions::new().with_damping(bad)),
            Err(Error::InvalidArgument(_))
        ));
    }
    assert!(matches!(
        pagerank(&snap, PageRankOptions::new().with_tolerance(-1.0)),
        Err(Error::InvalidArgument(_))
    ));
    let empty = pagerank(&Graph::directed().commit(""), PageRankOptions::new()).unwrap();
    assert!(empty.scores().is_empty() && empty.converged());
}

#[test]
fn label_propagation_matches_the_cdlp_definition() {
    for directed in [true, false] {
        for seed in 0..80u64 {
            let mut rng = Rng::new(0xCD1F + seed);
            let n = 1 + rng.below(15) as usize;
            let m = rng.below(3 * n as u64) as usize;
            let model = random_model(&mut rng, directed, n, m, 1);
            let snap = model.build().commit("");
            let iterations = rng.below(12) as u32;
            let got = label_propagation(&snap, iterations);
            let want = reference_cdlp(&model, got.iterations());
            let labels: BTreeMap<String, String> = got
                .labels()
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
            assert_eq!(labels, want, "directed {directed} seed {seed}");
            if got.converged() {
                assert_eq!(reference_cdlp(&model, got.iterations() + 3), want);
            } else {
                assert_eq!(got.iterations(), iterations);
            }
            let members: usize = got.communities().iter().map(Vec::len).sum();
            assert_eq!(members, model.nodes.len());
        }
    }
}

/// The same content built in a different order in a fresh lineage.
fn rebuilt_in_reverse(model: &Model) -> Snapshot {
    let mut g = Graph::new(model.directed);
    for n in model.nodes.iter().rev() {
        g.add_node(n).unwrap();
    }
    for ((u, v), w) in model.edges.iter().rev() {
        g.add_edge(u, v, *w).unwrap();
    }
    g.commit("")
}

#[test]
fn results_depend_only_on_content() {
    for seed in 0..20u64 {
        let mut rng = Rng::new(0xDE7E + seed);
        let model = random_model(&mut rng, seed % 2 == 0, 40, 120, 3);
        let a = model.build().commit("");
        let b = rebuilt_in_reverse(&model);
        // Bit-identical floating point results, not merely close ones.
        assert_eq!(
            pagerank(&a, PageRankOptions::new()).unwrap(),
            pagerank(&b, PageRankOptions::new()).unwrap()
        );
        assert_eq!(label_propagation(&a, 20), label_propagation(&b, 20));
    }
}

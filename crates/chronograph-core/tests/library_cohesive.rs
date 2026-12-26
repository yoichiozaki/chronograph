//! Cohesive subgraphs of the algorithm library: onion layers and truss numbers at scale.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc;
use std::time::Duration;

use chronograph_core::algorithms::generators::path_graph;
use chronograph_core::algorithms::{onion_layers, truss_numbers};
use chronograph_core::{Graph, Snapshot};

/// Runs `f` on another thread and fails if it does not return in ten minutes. What it guards
/// against takes hours; a busy machine takes minutes for what usually takes seconds.
fn in_time<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .expect("the call did not return in ten minutes")
}

fn random_graph(seed: u64, n: usize, density: u64) -> Snapshot {
    let mut state = seed;
    let mut next = move |k: u64| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) % k
    };
    let names: Vec<String> = (0..n).map(|i| format!("v{i:02}")).collect();
    let mut g = Graph::undirected();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    for i in 0..n {
        for j in i + 1..n {
            if next(density) == 0 {
                g.add_edge(&names[i], &names[j], 1).unwrap();
            }
        }
    }
    g.commit("random")
}

/// NetworkX's `onion_layers`, transcribed directly (quadratic, for small graphs).
fn onion_oracle(s: &Snapshot) -> BTreeMap<String, usize> {
    let mut nbrs: BTreeMap<String, BTreeSet<String>> = s
        .nodes()
        .iter()
        .map(|v| {
            let set = s
                .neighbors(v)
                .unwrap()
                .into_iter()
                .map(|(u, _)| u.to_string());
            (v.to_string(), set.collect())
        })
        .collect();
    let mut layers = BTreeMap::new();
    let (mut core, mut layer) = (1, 1);
    let isolated: Vec<String> = nbrs
        .iter()
        .filter(|(_, set)| set.is_empty())
        .map(|(v, _)| v.clone())
        .collect();
    for v in &isolated {
        layers.insert(v.clone(), layer);
        nbrs.remove(v);
    }
    if !isolated.is_empty() {
        layer = 2;
    }
    while !nbrs.is_empty() {
        let min = nbrs.values().map(BTreeSet::len).min().unwrap();
        core = core.max(min);
        let this: Vec<String> = nbrs
            .iter()
            .filter(|(_, set)| set.len() <= core)
            .map(|(v, _)| v.clone())
            .collect();
        for v in &this {
            layers.insert(v.clone(), layer);
            for u in nbrs.remove(v).unwrap() {
                if let Some(set) = nbrs.get_mut(&u) {
                    set.remove(v);
                }
            }
        }
        layer += 1;
    }
    layers
}

/// Each layer once rescanned every node: a path of n nodes has n / 2 layers, so the peeling took
/// quadratic time although it is documented as linear.
#[test]
fn onion_layers_peel_long_paths_in_linear_time() {
    for seed in 0..40 {
        let s = random_graph(seed, 18, 2 + seed % 5);
        let got: BTreeMap<String, usize> = onion_layers(&s)
            .unwrap()
            .into_iter()
            .map(|(v, l)| (v.to_string(), l))
            .collect();
        assert_eq!(got, onion_oracle(&s), "seed {seed}");
    }
    let layers = in_time(|| {
        let s = path_graph(300_000, false).unwrap();
        onion_layers(&s).unwrap()
    });
    assert_eq!(layers.len(), 300_000);
    assert_eq!(layers.values().copied().max(), Some(150_000));
    assert_eq!(layers["0"], 1);
    assert_eq!(layers["150000"], 150_000);
}

/// Trussness by definition: the largest k whose k-truss (edges repeatedly dropped while in
/// fewer than k - 2 triangles of the rest) keeps the edge.
fn truss_oracle(s: &Snapshot) -> BTreeMap<(String, String), usize> {
    let all: BTreeSet<(String, String)> = s
        .edges()
        .into_iter()
        .map(|(u, v, _)| (u.to_string(), v.to_string()))
        .collect();
    let mut out: BTreeMap<(String, String), usize> = all.iter().map(|e| (e.clone(), 2)).collect();
    for k in 3.. {
        let mut kept = all.clone();
        loop {
            let has = |a: &str, b: &str, set: &BTreeSet<(String, String)>| {
                let (x, y) = if a <= b { (a, b) } else { (b, a) };
                set.contains(&(x.to_string(), y.to_string()))
            };
            let weak: Vec<(String, String)> = kept
                .iter()
                .filter(|(u, v)| {
                    let triangles = s
                        .nodes()
                        .iter()
                        .filter(|w| has(u, w, &kept) && has(v, w, &kept))
                        .count();
                    triangles < k - 2
                })
                .cloned()
                .collect();
            if weak.is_empty() {
                break;
            }
            for e in weak {
                kept.remove(&e);
            }
        }
        if kept.is_empty() {
            break;
        }
        for e in kept {
            out.insert(e, k);
        }
    }
    out
}

/// A star whose center comes last in ID order once merged the center's whole row for every
/// edge, twice: quadratic work on a graph without a single triangle.
#[test]
fn truss_numbers_avoid_scanning_hub_rows() {
    for seed in 0..12 {
        let s = random_graph(seed, 12, 2 + seed % 3);
        let got: BTreeMap<(String, String), usize> = truss_numbers(&s)
            .unwrap()
            .into_iter()
            .map(|((u, v), t)| ((u.to_string(), v.to_string()), t))
            .collect();
        assert_eq!(got, truss_oracle(&s), "seed {seed}");
    }
    let truss = in_time(|| {
        let leaves = 200_000;
        let names: Vec<String> = (0..leaves).map(|i| format!("{i:06}")).collect();
        let mut g = Graph::undirected();
        g.add_node("z").unwrap();
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        g.add_edges(names.iter().map(|v| ("z", v.as_str(), 1)))
            .unwrap();
        truss_numbers(&g.commit("star")).unwrap()
    });
    assert_eq!(truss.len(), 200_000);
    assert!(truss.values().all(|&t| t == 2));
}

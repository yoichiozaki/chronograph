//! Community detection of the algorithm library: convergence, exact gains, connectivity and
//! parameter validation.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use chronograph_core::algorithms::generators::cycle_graph;
use chronograph_core::algorithms::{asyn_lpa_communities, kernighan_lin_bisection};
use chronograph_core::{Error, Graph, Snapshot};

/// Deterministic test randomness (independent of the library's generator).
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, k: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % k
    }
}

fn random_graph(seed: u64, n: usize, density: u64, directed: bool, max_weight: u64) -> Snapshot {
    let mut rng = Lcg(seed);
    let names: Vec<String> = (0..n).map(|i| format!("v{i:02}")).collect();
    let mut g = Graph::new(directed);
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    for i in 0..n {
        for j in 0..n {
            if (directed || i < j) && i != j && rng.below(density) == 0 {
                g.add_edge(&names[i], &names[j], rng.below(max_weight) + 1)
                    .unwrap();
            }
        }
    }
    g.commit("random")
}

fn group_of(groups: &[Vec<Arc<str>>]) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for (i, group) in groups.iter().enumerate() {
        for v in group {
            out.insert(v.to_string(), i);
        }
    }
    out
}

/// Every node with out-neighbors holds a label of greatest total out-neighbor weight.
fn locally_stable(s: &Snapshot, groups: &[Vec<Arc<str>>], weighted: bool) -> bool {
    let label = group_of(groups);
    s.nodes().iter().all(|v| {
        let nbrs = s.neighbors(v).unwrap();
        if nbrs.is_empty() {
            return true;
        }
        let mut total: BTreeMap<usize, u64> = BTreeMap::new();
        for (u, w) in nbrs {
            *total.entry(label[&*u]).or_default() += if weighted { w } else { 1 };
        }
        let top = total.values().copied().max().unwrap();
        total.get(&label[&**v]) == Some(&top)
    })
}

/// A directed cycle converges only to one community, slowly; an exhausted sweep budget must
/// be reported rather than returning labels that are not all most frequent.
#[test]
fn asynchronous_label_propagation_reports_an_exhausted_budget() {
    let s = cycle_graph(500, true).unwrap();
    match asyn_lpa_communities(&s, 0, false) {
        Ok(groups) => assert_eq!(groups.len(), 1),
        Err(err) => assert_eq!(err, Error::NoConvergence(50100)),
    }
    for seed in 0..10 {
        for directed in [false, true] {
            for weighted in [false, true] {
                let s = random_graph(seed, 25, 6, directed, 4);
                let groups = match asyn_lpa_communities(&s, seed, weighted) {
                    Ok(groups) => groups,
                    Err(Error::NoConvergence(_)) if directed => continue,
                    Err(err) => panic!("{err:?}"),
                };
                let members: BTreeSet<String> =
                    groups.iter().flatten().map(|v| v.to_string()).collect();
                assert_eq!(members.len(), s.node_count());
                assert!(locally_stable(&s, &groups, weighted), "seed {seed}");
            }
        }
    }
}

/// The exact weight of the edges between `side` and the other nodes.
fn cut(s: &Snapshot, side: &[Arc<str>]) -> u128 {
    let side: BTreeSet<&str> = side.iter().map(|v| &**v).collect();
    s.edges()
        .iter()
        .filter(|(u, v, _)| side.contains(&**u) != side.contains(&**v))
        .map(|&(_, _, w)| u128::from(w))
        .sum()
}

/// Weights near 2^54 differ by less than a float's resolution: rounded gains once accepted a
/// swap that raised the exact cut from 2^54 to 2^54 + 1.
#[test]
fn kernighan_lin_never_raises_the_exact_cut() {
    let h = 1u64 << 54;
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d", "e", "f"]).unwrap();
    g.add_edges([
        ("a", "b", h + 1),
        ("a", "e", h),
        ("b", "c", 1),
        ("d", "e", h - 1),
    ])
    .unwrap();
    let s = g.commit("near 2^54");
    let start: Vec<Arc<str>> = ["a", "b", "c"].iter().map(|&v| Arc::from(v)).collect();
    let (first, second) = kernighan_lin_bisection(&s, Some(&["a", "b", "c"]), 1, 0, true).unwrap();
    assert_eq!(cut(&s, &first), u128::from(h));
    assert_eq!((first.clone(), second.len()), (start, 3));
    let mut rng = Lcg(5);
    for seed in 0..40 {
        let n = 8;
        let names: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
        let mut g = Graph::undirected();
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        for i in 0..n {
            for j in i + 1..n {
                if rng.below(2) == 0 {
                    let w = match rng.below(3) {
                        0 => 1,
                        1 => h + rng.below(3),
                        _ => (1 << 62) - rng.below(3),
                    };
                    g.add_edge(&names[i], &names[j], w).unwrap();
                }
            }
        }
        let s = g.commit("mixed");
        let side: Vec<&str> = names[..n / 2].iter().map(String::as_str).collect();
        let before = cut(&s, &side.iter().map(|&v| Arc::from(v)).collect::<Vec<_>>());
        for max_iter in [1, 2, 10] {
            let (first, second) =
                kernighan_lin_bisection(&s, Some(&side), max_iter, seed, true).unwrap();
            assert_eq!(first.len() + second.len(), n);
            assert!(cut(&s, &first) <= before, "seed {seed}");
        }
    }
}

//! Community detection of the algorithm library: convergence, exact gains, connectivity and
//! parameter validation.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use chronograph_core::algorithms::generators::cycle_graph;
use chronograph_core::algorithms::{
    asyn_lpa_communities, fast_label_propagation_communities, kernighan_lin_bisection,
    leiden_communities,
};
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

/// Weights whose sums differ by less than a float's resolution: rounded votes once made ties of
/// strict preferences.
#[test]
fn label_propagation_counts_votes_exactly() {
    let w = 1u64 << 53;
    let build = |directed: bool, nodes: &[&str], edges: &[(&str, &str, u64)]| {
        let mut g = Graph::new(directed);
        g.add_nodes(nodes.iter().copied()).unwrap();
        g.add_edges(edges.iter().copied()).unwrap();
        g.commit("near 2^53")
    };
    let one = build(true, &["a", "b", "c"], &[("c", "a", w + 1), ("c", "b", w)]);
    let sum = build(
        true,
        &["c", "p", "p1", "p2", "q"],
        &[
            ("p1", "p", 1),
            ("p2", "p", 1),
            ("c", "p1", w / 2),
            ("c", "p2", w / 2),
            ("c", "p", 1),
            ("c", "q", w),
        ],
    );
    let own = build(
        false,
        &["a", "b"],
        &[("a", "a", w + 1), ("a", "b", w), ("b", "b", w + 1)],
    );
    let groups = |found: Vec<Vec<Arc<str>>>| -> Vec<String> {
        found.iter().map(|group| group.join(" ")).collect()
    };
    for seed in 0..50 {
        let asynchronous = |s| groups(asyn_lpa_communities(s, seed, true).unwrap());
        assert_eq!(asynchronous(&one), ["a c", "b"], "seed {seed}");
        assert_eq!(asynchronous(&sum), ["c p p1 p2", "q"], "seed {seed}");
        let fast = fast_label_propagation_communities(&own, seed, true).unwrap();
        assert_eq!(groups(fast), ["a", "b"], "seed {seed}");

        let random = random_graph(seed, 14, 3, false, 4);
        let mut g = Graph::undirected();
        g.add_nodes(random.nodes().iter().map(|v| &**v)).unwrap();
        for (u, v, x) in random.edges() {
            g.add_edge(&u, &v, w / 2 + x).unwrap();
        }
        let s = g.commit("sums past 2^53");
        let fast = fast_label_propagation_communities(&s, seed, true).unwrap();
        assert!(locally_stable(&s, &fast, true), "seed {seed}");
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

/// Whether `part` induces a connected subgraph of `s` (a breadth-first search).
fn induces_connected(s: &Snapshot, part: &[Arc<str>]) -> bool {
    let inside: BTreeSet<&str> = part.iter().map(|v| &**v).collect();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut stack = vec![part[0].to_string()];
    seen.insert(part[0].to_string());
    while let Some(v) = stack.pop() {
        for (u, _) in s.neighbors(&v).unwrap() {
            if inside.contains(&*u) && seen.insert(u.to_string()) {
                stack.push(u.to_string());
            }
        }
    }
    seen.len() == part.len()
}

/// `a - b` and `c - d` meet only through `0`, which local moving joins to `y`'s side.
fn articulation(leaves: &str, bridge: u64) -> Snapshot {
    let mut g = Graph::undirected();
    let mut edges: Vec<(String, String, u64)> =
        vec![("a".into(), "b".into(), 4), ("c".into(), "d".into(), 4)];
    edges.extend("abcd".chars().map(|v| (v.to_string(), "0".into(), 6)));
    edges.push(("0".into(), "y".into(), bridge));
    edges.extend(leaves.chars().map(|v| (v.to_string(), "y".into(), 16)));
    for (u, v, _) in &edges {
        for id in [u, v] {
            if !g.has_node(id) {
                g.add_node(id).unwrap();
            }
        }
    }
    g.add_edges(edges.iter().map(|(u, v, w)| (u.as_str(), v.as_str(), *w)))
        .unwrap();
    g.commit("articulation")
}

/// Leiden promises connected communities; a level-limited exit and aggregating by unrefined
/// communities once returned `{a, b, c, d}` without `0`.
#[test]
fn leiden_communities_are_always_connected() {
    let mut cases: Vec<(Snapshot, f64, Option<usize>, u64)> = Vec::new();
    for level in [Some(1), Some(2), None] {
        cases.push((articulation("efg", 25), 0.01, level, 5));
    }
    for seed in [3867].into_iter().chain(0..40) {
        cases.push((articulation("efghi", 27), 1e9, None, seed));
    }
    for seed in 0..6 {
        let s = random_graph(seed, 30, 6, false, 9);
        for level in [Some(1), Some(2), None] {
            cases.push((s.clone(), 0.01, level, seed));
        }
    }
    for (s, theta, max_level, seed) in cases {
        for quality in ["cpm", "modularity"] {
            for resolution in [0.05, 1.0] {
                let parts =
                    leiden_communities(&s, resolution, quality, theta, max_level, seed, true)
                        .unwrap();
                let covered: usize = parts.iter().map(Vec::len).sum();
                assert_eq!(covered, s.node_count());
                for part in &parts {
                    assert!(
                        induces_connected(&s, part),
                        "{quality} {resolution} {max_level:?} seed {seed}: {part:?}"
                    );
                }
            }
        }
    }
}

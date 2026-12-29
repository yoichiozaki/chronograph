//! Real-valued edge costs (fractional and negative weights read from an attribute), checked
//! against brute force on small random graphs. Costs are multiples of 1/4 with small
//! magnitudes, so every floating-point sum is exact and results can be compared exactly.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use chronograph_core::algorithms::{
    all_pairs_bellman_ford_path_length, all_pairs_dijkstra_path_length, arc_values,
    bellman_ford_path, bellman_ford_path_length, compressed_adjacency, dijkstra_path,
    dijkstra_path_length, find_negative_cycle, johnson, maximum_spanning_edges,
    minimum_spanning_edges, multi_source_dijkstra_path_length, negative_edge_cycle,
    single_source_bellman_ford, single_source_bellman_ford_path_length, single_source_dijkstra,
    single_source_dijkstra_path_length,
};
use chronograph_core::{BigInt, Error, Graph, Snapshot, Value};
use common::Rng;

fn name(i: usize) -> String {
    format!("n{i}")
}

/// A random graph with its arc costs (both directions of an undirected edge).
struct Case {
    n: usize,
    arcs: BTreeMap<(usize, usize), f64>,
    edges: Vec<(usize, usize, f64)>,
    snapshot: Snapshot,
}

fn random_case(rng: &mut Rng, directed: bool, negative: bool) -> Case {
    let n = 2 + rng.below(5) as usize;
    let mut g = Graph::new(directed);
    for i in 0..n {
        g.add_node(&name(i)).unwrap();
    }
    let (mut arcs, mut edges) = (BTreeMap::new(), Vec::new());
    let shift = if negative { 1.0 } else { 0.0 };
    for _ in 0..rng.below(12) {
        let (u, v) = (rng.below(n as u64) as usize, rng.below(n as u64) as usize);
        let (u, v) = if directed || u <= v { (u, v) } else { (v, u) };
        if arcs.contains_key(&(u, v)) {
            continue;
        }
        let weight = 1 + rng.below(4);
        g.add_edge(&name(u), &name(v), weight).unwrap();
        let cost = match rng.below(3) {
            0 => weight as f64,
            1 => {
                let c = rng.below(13) as f64 / 4.0 - shift;
                g.set_edge_attr(&name(u), &name(v), "cost", Value::Float(c))
                    .unwrap();
                c
            }
            _ => {
                let c = rng.below(5) as i64 - shift as i64;
                g.set_edge_attr(&name(u), &name(v), "cost", Value::Int(c))
                    .unwrap();
                c as f64
            }
        };
        edges.push((u, v, cost));
        arcs.insert((u, v), cost);
        if !directed {
            arcs.insert((v, u), cost);
        }
    }
    Case {
        n,
        arcs,
        edges,
        snapshot: g.commit("case"),
    }
}

impl Case {
    fn reachable(&self, s: usize) -> Vec<bool> {
        let mut seen = vec![false; self.n];
        let mut stack = vec![s];
        seen[s] = true;
        while let Some(u) = stack.pop() {
            for (&(a, b), _) in self.arcs.range((u, 0)..(u + 1, 0)) {
                debug_assert_eq!(a, u);
                if !seen[b] {
                    seen[b] = true;
                    stack.push(b);
                }
            }
        }
        seen
    }

    /// Every simple cycle of the arc graph (a 2-cycle for each undirected edge, self-loops
    /// included), as node lists without the repeated first node.
    fn cycles(&self) -> Vec<Vec<usize>> {
        fn extend(case: &Case, start: usize, path: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
            let u = *path.last().unwrap();
            for (&(_, v), _) in case.arcs.range((u, 0)..(u + 1, 0)) {
                if v == start {
                    out.push(path.clone());
                } else if v > start && !path.contains(&v) {
                    path.push(v);
                    extend(case, start, path, out);
                    path.pop();
                }
            }
        }
        let mut out = Vec::new();
        for start in 0..self.n {
            extend(self, start, &mut vec![start], &mut out);
        }
        out
    }

    fn cost(&self, walk: &[usize]) -> f64 {
        walk.windows(2).map(|w| self.arcs[&(w[0], w[1])]).sum()
    }

    fn negative_cycle_from(&self, s: usize) -> bool {
        let seen = self.reachable(s);
        self.cycles().iter().any(|c| {
            let mut closed = c.clone();
            closed.push(c[0]);
            self.cost(&closed) < 0.0 && seen[c[0]]
        })
    }

    /// Cheapest simple-path costs from `s` (valid when no negative cycle is reachable).
    fn best(&self, s: usize) -> BTreeMap<usize, f64> {
        fn walk(case: &Case, path: &mut Vec<usize>, cost: f64, best: &mut BTreeMap<usize, f64>) {
            let u = *path.last().unwrap();
            let entry = best.entry(u).or_insert(f64::INFINITY);
            if cost < *entry {
                *entry = cost;
            }
            for (&(_, v), &c) in case.arcs.range((u, 0)..(u + 1, 0)) {
                if !path.contains(&v) && c < f64::INFINITY {
                    path.push(v);
                    walk(case, path, cost + c, best);
                    path.pop();
                }
            }
        }
        let mut best = BTreeMap::new();
        walk(self, &mut vec![s], 0.0, &mut best);
        best
    }

    fn index(&self, id: &str) -> usize {
        id[1..].parse().unwrap()
    }

    fn walk_of(&self, path: &[Arc<str>]) -> Vec<usize> {
        path.iter().map(|id| self.index(id)).collect()
    }

    fn assert_path(&self, s: usize, v: usize, path: &[Arc<str>], cost: f64) {
        let walk = self.walk_of(path);
        assert_eq!((walk[0], *walk.last().unwrap()), (s, v), "{path:?}");
        assert!(
            walk.windows(2)
                .all(|w| self.arcs.contains_key(&(w[0], w[1])))
        );
        assert_eq!(self.cost(&walk), cost, "{path:?}");
    }

    fn assert_negative_cycle(&self, cycle: &[Arc<str>]) {
        let walk = self.walk_of(cycle);
        assert!(
            walk.len() >= 2 && walk[0] == *walk.last().unwrap(),
            "{cycle:?}"
        );
        assert!(
            walk.windows(2)
                .all(|w| self.arcs.contains_key(&(w[0], w[1])))
        );
        assert!(self.cost(&walk) < 0.0, "{cycle:?} is not negative");
        let smallest = walk.iter().min().unwrap();
        assert_eq!(walk[0], *smallest, "cycles start at their smallest node");
    }

    fn spanning_total(&self, maximum: bool) -> f64 {
        // Brute force over edge subsets: a spanning forest has n - c edges and no cycle.
        let edges: Vec<(usize, usize, f64)> =
            self.edges.iter().copied().filter(|e| e.0 != e.1).collect();
        let mut parent: Vec<usize> = (0..self.n).collect();
        fn find(p: &mut [usize], mut x: usize) -> usize {
            while p[x] != x {
                x = p[x];
            }
            x
        }
        for &(u, v, _) in &edges {
            let (a, b) = (find(&mut parent, u), find(&mut parent, v));
            parent[a] = b;
        }
        let components = (0..self.n).filter(|&v| find(&mut parent, v) == v).count();
        let size = self.n - components;
        let mut best: Option<f64> = None;
        for mask in 0u32..(1 << edges.len()) {
            if mask.count_ones() as usize != size {
                continue;
            }
            let mut p: Vec<usize> = (0..self.n).collect();
            let mut total = 0.0;
            let mut forest = true;
            for (i, &(u, v, c)) in edges.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    let (a, b) = (find(&mut p, u), find(&mut p, v));
                    if a == b {
                        forest = false;
                        break;
                    }
                    p[a] = b;
                    total += c;
                }
            }
            if forest {
                best = Some(match best {
                    Some(b) if maximum => b.max(total),
                    Some(b) => b.min(total),
                    None => total,
                });
            }
        }
        best.unwrap_or(0.0)
    }
}

#[test]
fn bellman_ford_and_johnson_match_brute_force() {
    let mut rng = Rng::new(0x5eed_f00d);
    let (mut negative_cases, mut clean_cases) = (0, 0);
    for round in 0..400 {
        let case = random_case(&mut rng, round % 2 == 0, true);
        let s = &case.snapshot;
        let any_negative = case.cycles().iter().any(|c| {
            let mut closed = c.clone();
            closed.push(c[0]);
            case.cost(&closed) < 0.0
        });
        assert_eq!(negative_edge_cycle(s, "cost").unwrap(), any_negative);
        if any_negative {
            negative_cases += 1;
            assert!(matches!(johnson(s, "cost"), Err(Error::NegativeCycle(_))));
            assert!(matches!(
                all_pairs_bellman_ford_path_length(s, "cost"),
                Err(Error::NegativeCycle(_))
            ));
        } else {
            clean_cases += 1;
            let paths = johnson(s, "cost").unwrap();
            let lengths = all_pairs_bellman_ford_path_length(s, "cost").unwrap();
            for src in 0..case.n {
                let best = case.best(src);
                let from = &paths[name(src).as_str()];
                assert_eq!(from.len(), best.len());
                for (&v, &cost) in &best {
                    case.assert_path(src, v, &from[name(v).as_str()], cost);
                    assert_eq!(lengths[name(src).as_str()][name(v).as_str()], cost);
                }
            }
        }
        for src in 0..case.n {
            let id = name(src);
            let result = single_source_bellman_ford(s, &id, "cost");
            if case.negative_cycle_from(src) {
                match result {
                    Err(Error::NegativeCycle(cycle)) => {
                        let cycle: Vec<Arc<str>> =
                            cycle.iter().map(|x| x.as_str().into()).collect();
                        case.assert_negative_cycle(&cycle);
                    }
                    other => panic!("expected a negative cycle, got {other:?}"),
                }
                let found = find_negative_cycle(s, &id, "cost").unwrap().unwrap();
                case.assert_negative_cycle(&found);
                assert!(case.reachable(src)[case.index(&found[0])]);
                assert!(bellman_ford_path_length(s, &id, &id, "cost").is_err());
            } else {
                let (dist, paths) = result.unwrap();
                let best = case.best(src);
                assert_eq!(dist.len(), best.len());
                for (&v, &cost) in &best {
                    assert_eq!(dist[name(v).as_str()], cost);
                    case.assert_path(src, v, &paths[name(v).as_str()], cost);
                }
                assert_eq!(
                    single_source_bellman_ford_path_length(s, &id, "cost").unwrap(),
                    dist
                );
                assert_eq!(find_negative_cycle(s, &id, "cost").unwrap(), None);
                for v in 0..case.n {
                    let expected = best.get(&v).copied();
                    assert_eq!(
                        bellman_ford_path_length(s, &id, &name(v), "cost").unwrap(),
                        expected
                    );
                    let path = bellman_ford_path(s, &id, &name(v), "cost").unwrap();
                    assert_eq!(path.is_some(), expected.is_some());
                    if let (Some(path), Some(cost)) = (path, expected) {
                        case.assert_path(src, v, &path, cost);
                    }
                }
            }
        }
    }
    assert!(
        negative_cases > 50 && clean_cases > 50,
        "{negative_cases} / {clean_cases}"
    );
}

#[test]
fn dijkstra_matches_brute_force_and_rejects_negative_costs() {
    let mut rng = Rng::new(0xd115);
    for round in 0..300 {
        let case = random_case(&mut rng, round % 2 == 1, false);
        let s = &case.snapshot;
        let all = all_pairs_dijkstra_path_length(s, "cost", None).unwrap();
        for src in 0..case.n {
            let id = name(src);
            let best = case.best(src);
            let (dist, paths) = single_source_dijkstra(s, &id, "cost", None).unwrap();
            assert_eq!(dist.len(), best.len());
            for (&v, &cost) in &best {
                assert_eq!(dist[name(v).as_str()], cost);
                case.assert_path(src, v, &paths[name(v).as_str()], cost);
                assert_eq!(
                    dijkstra_path_length(s, &id, &name(v), "cost").unwrap(),
                    Some(cost)
                );
                let path = dijkstra_path(s, &id, &name(v), "cost").unwrap().unwrap();
                case.assert_path(src, v, &path, cost);
            }
            assert_eq!(all[id.as_str()], dist);
            let cutoff = 1.5;
            let near = single_source_dijkstra_path_length(s, &id, "cost", Some(cutoff)).unwrap();
            let expected: Vec<(usize, f64)> = best
                .iter()
                .filter(|&(_, &c)| c <= cutoff)
                .map(|(&v, &c)| (v, c))
                .collect();
            let got: Vec<(usize, f64)> = near.iter().map(|(k, &c)| (case.index(k), c)).collect();
            assert_eq!(got, expected);
        }
        if case.n >= 2 {
            let multi = multi_source_dijkstra_path_length(s, &["n0", "n1"], "cost", None).unwrap();
            for (v, c) in &multi {
                let v = case.index(v);
                let expected = [0, 1]
                    .iter()
                    .filter_map(|&src| case.best(src).get(&v).copied())
                    .fold(f64::INFINITY, f64::min);
                assert_eq!(*c, expected);
            }
        }
    }
    // A negative cost anywhere is rejected, even if unreachable from the source.
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("c", "b", 1)]).unwrap();
    g.set_edge_attr("c", "b", "cost", -0.5).unwrap();
    let s = g.commit("negative");
    let err = dijkstra_path_length(&s, "a", "b", "cost").unwrap_err();
    assert!(err.to_string().contains("Bellman"), "{err}");
    assert_eq!(
        bellman_ford_path_length(&s, "a", "b", "cost").unwrap(),
        Some(1.0)
    );
}

#[test]
fn spanning_edges_match_brute_force() {
    let mut rng = Rng::new(0x5a);
    for _ in 0..200 {
        let case = random_case(&mut rng, false, true);
        for maximum in [false, true] {
            let forest = if maximum {
                maximum_spanning_edges(&case.snapshot, "cost").unwrap()
            } else {
                minimum_spanning_edges(&case.snapshot, "cost").unwrap()
            };
            let total: f64 = forest.iter().map(|e| e.2).sum();
            assert_eq!(total, case.spanning_total(maximum));
            assert!(
                forest
                    .windows(2)
                    .all(|w| (&w[0].0, &w[0].1) < (&w[1].0, &w[1].1))
            );
            assert!(forest.iter().all(|(u, v, _)| u <= v));
        }
    }
    let directed = Graph::directed().commit("d");
    assert_eq!(
        minimum_spanning_edges(&directed, "cost"),
        Err(Error::RequiresUndirected)
    );
}

#[test]
fn costs_are_validated_and_infinite_costs_block_paths() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 7), ("b", "c", 1), ("a", "c", 100)])
        .unwrap();
    g.set_edge_attr("a", "b", "cost", 0.25).unwrap();
    g.set_edge_attr("a", "c", "cost", f64::INFINITY).unwrap();
    let s = g.commit("costs");
    // Missing attributes fall back to the integer weight; +inf is impassable.
    assert_eq!(
        dijkstra_path_length(&s, "a", "c", "cost").unwrap(),
        Some(1.25)
    );
    assert_eq!(
        dijkstra_path(&s, "a", "c", "cost").unwrap().unwrap(),
        vec![Arc::from("a"), Arc::from("b"), Arc::from("c")]
    );
    assert_eq!(
        dijkstra_path_length(&s, "a", "c", "other").unwrap(),
        Some(8.0)
    );
    assert_eq!(dijkstra_path_length(&s, "c", "a", "cost").unwrap(), None);
    let mut blocked = s.branch();
    blocked
        .set_edge_attr("b", "c", "cost", f64::INFINITY)
        .unwrap();
    let blocked = blocked.commit("blocked");
    assert_eq!(
        dijkstra_path_length(&blocked, "a", "c", "cost").unwrap(),
        None
    );
    assert_eq!(bellman_ford_path(&blocked, "a", "c", "cost").unwrap(), None);
    for bad in [
        Value::Float(f64::NAN),
        Value::Float(f64::NEG_INFINITY),
        Value::Bool(true),
        Value::from("1"),
        Value::from(vec![Value::Int(1)]),
    ] {
        let mut w = s.branch();
        w.set_edge_attr("b", "c", "cost", bad.clone()).unwrap();
        let w = w.commit("bad");
        let err = dijkstra_path_length(&w, "a", "c", "cost").unwrap_err();
        assert!(
            matches!(&err, Error::InvalidArgument(m) if m.contains(r#"edge ("b", "c")"#)),
            "{bad}: {err}"
        );
        assert!(negative_edge_cycle(&w, "cost").is_err());
    }
    assert_eq!(
        dijkstra_path_length(&s, "zz", "a", "cost"),
        Err(Error::NodeNotFound("zz".into()))
    );
    assert_eq!(
        bellman_ford_path(&s, "a", "zz", "cost"),
        Err(Error::NodeNotFound("zz".into()))
    );
    assert!(single_source_dijkstra(&s, "a", "cost", Some(f64::NAN)).is_err());
    assert!(multi_source_dijkstra_path_length(&s, &[], "cost", None).is_err());
}

#[test]
fn negative_undirected_edges_and_self_loops_are_negative_cycles() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1)]).unwrap();
    g.set_edge_attr("b", "c", "cost", -1).unwrap();
    let s = g.commit("undirected");
    let cycle = find_negative_cycle(&s, "a", "cost").unwrap().unwrap();
    assert_eq!(cycle, vec![Arc::from("b"), Arc::from("c"), Arc::from("b")]);
    let err = single_source_bellman_ford(&s, "a", "cost").unwrap_err();
    assert_eq!(
        err,
        Error::NegativeCycle(vec!["b".into(), "c".into(), "b".into()])
    );
    assert_eq!(
        err.to_string(),
        r#"graph has a cycle of negative cost: "b" -> "c" -> "b""#
    );
    let mut d = Graph::directed();
    d.add_nodes(["a", "b"]).unwrap();
    d.add_edges([("a", "b", 1), ("b", "b", 1)]).unwrap();
    d.set_edge_attr("b", "b", "cost", -0.5).unwrap();
    let d = d.commit("loop");
    assert_eq!(
        find_negative_cycle(&d, "a", "cost").unwrap().unwrap(),
        vec![Arc::from("b"), Arc::from("b")]
    );
    assert_eq!(
        find_negative_cycle(&d, "b", "cost").unwrap().unwrap().len(),
        2
    );
    // A negative arc without a cycle is fine for Bellman–Ford and Johnson.
    let mut e = Graph::directed();
    e.add_nodes(["a", "b", "c"]).unwrap();
    e.add_edges([("a", "b", 4), ("a", "c", 1), ("c", "b", 1)])
        .unwrap();
    e.set_edge_attr("c", "b", "cost", -2.5).unwrap();
    let e = e.commit("dag");
    assert_eq!(
        bellman_ford_path_length(&e, "a", "b", "cost").unwrap(),
        Some(-1.5)
    );
    assert_eq!(
        johnson(&e, "cost").unwrap()["a"]["b"],
        vec![Arc::from("a"), Arc::from("c"), Arc::from("b")]
    );
    assert!(!negative_edge_cycle(&e, "cost").unwrap());
}

/// A directed graph with the given extra nodes and `(u, v, cost)` arcs (integer weight 1).
fn costed(nodes: &[&str], arcs: &[(&str, &str, f64)]) -> Snapshot {
    let mut g = Graph::directed();
    let mut names: Vec<&str> = nodes.to_vec();
    names.extend(arcs.iter().flat_map(|&(u, v, _)| [u, v]));
    names.sort_unstable();
    names.dedup();
    g.add_nodes(names).unwrap();
    for &(u, v, c) in arcs {
        g.add_edge(u, v, 1).unwrap();
        g.set_edge_attr(u, v, "cost", c).unwrap();
    }
    g.commit("costs")
}

fn ids(path: &[&str]) -> Vec<Arc<str>> {
    path.iter().map(|&x| Arc::from(x)).collect()
}

#[test]
fn bellman_ford_detects_negative_cycles_that_float_sums_lose() {
    // A self-loop of -1e308 saturates float sums at -inf; -1 next to -2**54 rounds away; so do
    // longer cycles at any magnitude, including those beyond 128-bit fixed point.
    let tiny = 2f64.powi(-1000);
    type Case<'a> = (&'a [&'a str], Vec<(&'a str, &'a str, f64)>, &'a [&'a str]);
    let cases: [Case; 7] = [
        (&[], vec![("a", "a", -1e308)], &["a", "a"]),
        (&["b", "c"], vec![("a", "a", -1e308)], &["a", "a"]),
        (
            &[],
            vec![("a", "b", -(2f64.powi(54))), ("b", "b", -1.0)],
            &["b", "b"],
        ),
        (
            &[],
            vec![
                ("a", "b", -(2f64.powi(54))),
                ("b", "c", -1.0),
                ("c", "b", 0.0),
            ],
            &["b", "c", "b"],
        ),
        (
            &[],
            vec![
                ("a", "b", -(2f64.powi(100))),
                ("b", "c", -(2f64.powi(-30))),
                ("c", "b", 0.0),
            ],
            &["b", "c", "b"],
        ),
        (
            &[],
            vec![
                ("a", "b", -(2f64.powi(1000))),
                ("b", "c", -tiny),
                ("c", "b", 0.0),
            ],
            &["b", "c", "b"],
        ),
        // Zero only up to rounding: 0.1 + 0.2 - fl(0.1 + 0.2) is -2**-55 exactly.
        (
            &[],
            vec![("a", "b", 0.1), ("b", "c", 0.2), ("c", "a", -(0.1 + 0.2))],
            &["a", "b", "c", "a"],
        ),
    ];
    for (nodes, arcs, cycle) in &cases {
        let s = costed(nodes, arcs);
        assert!(negative_edge_cycle(&s, "cost").unwrap(), "{arcs:?}");
        assert_eq!(
            find_negative_cycle(&s, "a", "cost").unwrap(),
            Some(ids(cycle))
        );
        let err = single_source_bellman_ford_path_length(&s, "a", "cost").unwrap_err();
        assert_eq!(
            err,
            Error::NegativeCycle(cycle.iter().map(|x| x.to_string()).collect())
        );
        assert!(matches!(johnson(&s, "cost"), Err(Error::NegativeCycle(_))));
    }
    // Unreachable from an isolated source.
    let s = costed(&["b", "c"], &[("a", "a", -1e308)]);
    assert_eq!(find_negative_cycle(&s, "b", "cost").unwrap(), None);
    assert_eq!(
        single_source_bellman_ford_path_length(&s, "b", "cost").unwrap(),
        [(Arc::from("b"), 0.0)].into_iter().collect()
    );
    // Positive only up to rounding: 0.1 + 0.2 - 0.3 is 2**-55 exactly, not a negative cycle.
    let s = costed(&[], &[("a", "b", 0.1), ("b", "c", 0.2), ("c", "a", -0.3)]);
    assert!(!negative_edge_cycle(&s, "cost").unwrap());
    assert_eq!(
        bellman_ford_path_length(&s, "a", "c", "cost").unwrap(),
        Some(0.1 + 0.2)
    );
    // Exactly zero after a huge prefix: no cycle, and float sums along the tree.
    let big = 2f64.powi(1000);
    let s = costed(&[], &[("a", "b", big), ("b", "c", tiny), ("c", "b", -tiny)]);
    assert!(!negative_edge_cycle(&s, "cost").unwrap());
    assert_eq!(
        bellman_ford_path(&s, "a", "c", "cost").unwrap(),
        Some(ids(&["a", "b", "c"]))
    );
    assert_eq!(
        bellman_ford_path_length(&s, "a", "c", "cost").unwrap(),
        Some(big)
    );
}

#[test]
fn bellman_ford_reports_unrepresentable_distances() {
    // No cycle, but the cheapest cost to c is -2e308.
    let s = costed(&[], &[("a", "b", -1e308), ("b", "c", -1e308)]);
    assert!(!negative_edge_cycle(&s, "cost").unwrap());
    assert_eq!(
        bellman_ford_path(&s, "a", "c", "cost").unwrap(),
        Some(ids(&["a", "b", "c"]))
    );
    assert_eq!(
        bellman_ford_path_length(&s, "a", "b", "cost").unwrap(),
        Some(-1e308)
    );
    for err in [
        bellman_ford_path_length(&s, "a", "c", "cost").unwrap_err(),
        single_source_bellman_ford(&s, "a", "cost").unwrap_err(),
        all_pairs_bellman_ford_path_length(&s, "cost").unwrap_err(),
    ] {
        assert_eq!(err, Error::Overflow("distance"));
    }
}

#[test]
fn finite_costs_whose_sum_overflows_keep_their_route() {
    let chain = [("a", "b", 1e308), ("b", "c", 1e308)];
    let s = costed(&[], &chain);
    let route = Some(ids(&["a", "b", "c"]));
    assert_eq!(dijkstra_path(&s, "a", "c", "cost").unwrap(), route);
    assert_eq!(bellman_ford_path(&s, "a", "c", "cost").unwrap(), route);
    for err in [
        dijkstra_path_length(&s, "a", "c", "cost").unwrap_err(),
        bellman_ford_path_length(&s, "a", "c", "cost").unwrap_err(),
        single_source_dijkstra_path_length(&s, "a", "cost", None).unwrap_err(),
        single_source_dijkstra(&s, "a", "cost", Some(f64::INFINITY)).unwrap_err(),
        multi_source_dijkstra_path_length(&s, &["a"], "cost", None).unwrap_err(),
        all_pairs_dijkstra_path_length(&s, "cost", None).unwrap_err(),
    ] {
        assert_eq!(err, Error::Overflow("distance"));
    }
    assert_eq!(
        dijkstra_path_length(&s, "a", "b", "cost").unwrap(),
        Some(1e308)
    );
    // A finite cutoff excludes the unrepresentable cost.
    assert_eq!(
        single_source_dijkstra_path_length(&s, "a", "cost", Some(1e308)).unwrap(),
        [(Arc::from("a"), 0.0), (Arc::from("b"), 1e308)]
            .into_iter()
            .collect()
    );
    // A cheaper representable route wins; only an explicit barrier leaves no route.
    let s = costed(&[], &[chain[0], chain[1], ("a", "c", 5.0)]);
    assert_eq!(
        dijkstra_path(&s, "a", "c", "cost").unwrap(),
        Some(ids(&["a", "c"]))
    );
    assert_eq!(
        dijkstra_path_length(&s, "a", "c", "cost").unwrap(),
        Some(5.0)
    );
    assert_eq!(
        bellman_ford_path_length(&s, "a", "c", "cost").unwrap(),
        Some(5.0)
    );
    let s = costed(&[], &[chain[0], ("b", "c", f64::INFINITY)]);
    assert_eq!(dijkstra_path(&s, "a", "c", "cost").unwrap(), None);
    assert_eq!(dijkstra_path_length(&s, "a", "c", "cost").unwrap(), None);
    assert_eq!(bellman_ford_path(&s, "a", "c", "cost").unwrap(), None);
}

#[test]
fn johnson_keeps_cost_differences_that_reweighting_rounds_away() {
    // The potential -2**54 of t lifts s -> t to 2**54 + 2 and s -> a -> t to 2**54 + 1,
    // which round to the same float.
    let big = 2f64.powi(54);
    for x in [false, true] {
        let mut arcs = vec![("s", "t", 2.0), ("s", "a", 1.0), ("a", "t", 0.0)];
        if x {
            arcs.push(("x", "t", -big));
        }
        let s = costed(&[], &arcs);
        assert_eq!(
            johnson(&s, "cost").unwrap()["s"]["t"],
            ids(&["s", "a", "t"])
        );
        assert_eq!(
            bellman_ford_path(&s, "s", "t", "cost").unwrap(),
            Some(ids(&["s", "a", "t"]))
        );
    }
    // Random DAGs mixing costs of magnitude 2**54 with small ones: every path Johnson returns
    // has exactly the minimum cost, computed exactly in integers.
    let mut rng = Rng::new(24);
    for _ in 0..300 {
        let n = 2 + rng.below(6) as usize;
        let mut cost = vec![vec![None; n]; n];
        let mut arcs = Vec::new();
        let names: Vec<String> = (0..n).map(name).collect();
        for u in 0..n {
            for v in u + 1..n {
                if rng.below(2) == 0 {
                    let c: i64 = match rng.below(4) {
                        0 => -(1 << 54),
                        1 => 1 << 54,
                        _ => rng.below(4) as i64 - 1,
                    };
                    cost[u][v] = Some(i128::from(c));
                    arcs.push((names[u].as_str(), names[v].as_str(), c as f64));
                }
            }
        }
        let snapshot = costed(&names.iter().map(String::as_str).collect::<Vec<_>>(), &arcs);
        let paths = johnson(&snapshot, "cost").unwrap();
        for s in 0..n {
            // Index order is a topological order.
            let mut best: Vec<Option<i128>> = vec![None; n];
            best[s] = Some(0);
            for u in s..n {
                let Some(d) = best[u] else { continue };
                for v in u + 1..n {
                    if let Some(c) = cost[u][v]
                        && best[v].is_none_or(|b| d + c < b)
                    {
                        best[v] = Some(d + c);
                    }
                }
            }
            let from = &paths[names[s].as_str()];
            assert_eq!(from.len(), best.iter().flatten().count());
            for (t, path) in from {
                let walk: Vec<usize> = path.iter().map(|x| x[1..].parse().unwrap()).collect();
                let total: i128 = walk.windows(2).map(|w| cost[w[0]][w[1]].unwrap()).sum();
                let t: usize = t[1..].parse().unwrap();
                assert_eq!(Some(total), best[t], "{path:?}");
            }
        }
    }
}

#[test]
fn spanning_edges_tie_equal_costs_whatever_the_sign_of_zero() {
    for (zero, other) in [(0.0, -0.0), (-0.0, 0.0)] {
        for order in [["a", "b", "c"], ["c", "b", "a"]] {
            let mut g = Graph::undirected();
            g.add_nodes(order).unwrap();
            for (u, v, c) in [("b", "c", other), ("a", "c", zero), ("a", "b", zero)] {
                g.add_edge(u, v, 1).unwrap();
                g.set_edge_attr(u, v, "cost", c).unwrap();
            }
            let s = g.commit("zeros");
            for forest in [
                minimum_spanning_edges(&s, "cost").unwrap(),
                maximum_spanning_edges(&s, "cost").unwrap(),
            ] {
                let pairs: Vec<(&str, &str)> =
                    forest.iter().map(|(u, v, _)| (&**u, &**v)).collect();
                assert_eq!(pairs, [("a", "b"), ("a", "c")]);
            }
        }
    }
}

/// Integer costs that floats round, cancel or confuse.
const LARGE: [i64; 14] = [
    1 << 53,
    (1 << 53) + 1,
    (1 << 53) + 2,
    -(1 << 53),
    -(1 << 53) - 1,
    i64::MAX,
    i64::MAX - 1,
    -i64::MAX,
    i64::MIN,
    1,
    -1,
    2,
    -2,
    0,
];

/// A random graph whose costs are large integers: attributes, or the weight itself (up to
/// `u64::MAX`) where an edge has none. With its arcs' exact costs.
struct Integers {
    n: usize,
    arcs: BTreeMap<(usize, usize), i128>,
    edges: Vec<(usize, usize, i128)>,
    snapshot: Snapshot,
}

fn integer_case(rng: &mut Rng, directed: bool, nonnegative: bool) -> Integers {
    let n = 2 + rng.below(5) as usize;
    let mut g = Graph::new(directed);
    for i in 0..n {
        g.add_node(&name(i)).unwrap();
    }
    let (mut arcs, mut edges) = (BTreeMap::new(), Vec::new());
    for _ in 0..rng.below(12) {
        let (u, v) = (rng.below(n as u64) as usize, rng.below(n as u64) as usize);
        let (u, v) = if directed || u <= v { (u, v) } else { (v, u) };
        if arcs.contains_key(&(u, v)) {
            continue;
        }
        let cost = if rng.below(4) == 0 {
            let weight =
                [u64::MAX, u64::MAX - 1, (1 << 63) + 1, (1 << 53) + 1, 1][rng.below(5) as usize];
            g.add_edge(&name(u), &name(v), weight).unwrap();
            i128::from(weight)
        } else {
            let x = *rng.pick(&LARGE);
            let x = if nonnegative { x.max(0) } else { x };
            g.add_edge(&name(u), &name(v), 1).unwrap();
            g.set_edge_attr(&name(u), &name(v), "cost", Value::Int(x))
                .unwrap();
            i128::from(x)
        };
        edges.push((u, v, cost));
        arcs.insert((u, v), cost);
        if !directed {
            arcs.insert((v, u), cost);
        }
    }
    Integers {
        n,
        arcs,
        edges,
        snapshot: g.commit("integers"),
    }
}

impl Integers {
    /// Exact distances by Floyd and Warshall's recurrence, whose diagonal turns negative exactly
    /// if the graph has a negative cycle.
    fn distances(&self) -> Vec<Vec<Option<i128>>> {
        let mut d = vec![vec![None; self.n]; self.n];
        for (v, row) in d.iter_mut().enumerate() {
            row[v] = Some(0);
        }
        for (&(u, v), &c) in &self.arcs {
            d[u][v] = Some(d[u][v].map_or(c, |x: i128| x.min(c)));
        }
        for k in 0..self.n {
            for i in 0..self.n {
                for j in 0..self.n {
                    if let (Some(a), Some(b)) = (d[i][k], d[k][j]) {
                        d[i][j] = Some(d[i][j].map_or(a + b, |x| x.min(a + b)));
                    }
                }
            }
        }
        d
    }

    fn cost(&self, path: &[Arc<str>]) -> i128 {
        let walk: Vec<usize> = path.iter().map(|x| x[1..].parse().unwrap()).collect();
        walk.windows(2).map(|w| self.arcs[&(w[0], w[1])]).sum()
    }
}

#[test]
fn integer_costs_stay_exact_beyond_2_to_the_53() {
    // Rings: rounding their costs to floats once missed the first two negative cycles and
    // reported the next two, which cost exactly nothing.
    let n = 1i64 << 53;
    let rings: [(&[i64], bool); 6] = [
        (&[n, -n - 1], true),
        (&[i64::MAX, -i64::MAX, -1], true),
        (&[n + 1, -n, -1], false),
        (&[i64::MIN, i64::MAX, 1], false),
        (&[i64::MIN, i64::MAX], true),
        (&[n + 1, -n], false),
    ];
    for (costs, negative) in rings {
        let mut g = Graph::directed();
        g.add_nodes((0..costs.len()).map(name)).unwrap();
        for (i, &c) in costs.iter().enumerate() {
            let (u, v) = (name(i), name((i + 1) % costs.len()));
            g.add_edge(&u, &v, 1).unwrap();
            g.set_edge_attr(&u, &v, "cost", Value::Int(c)).unwrap();
        }
        let s = g.commit("ring");
        assert_eq!(
            negative_edge_cycle(&s, "cost").unwrap(),
            negative,
            "{costs:?}"
        );
        assert_eq!(johnson(&s, "cost").is_err(), negative);
        let last = bellman_ford_path_length(&s, "n0", &name(costs.len() - 1), "cost");
        if !negative {
            // Whole numbers add up exactly and are rounded once.
            let total: i128 = costs[..costs.len() - 1]
                .iter()
                .map(|&c| i128::from(c))
                .sum();
            assert_eq!(last, Ok(Some(total as f64)));
        }
    }
    let mut rng = Rng::new(0x287);
    let mut negative = 0;
    for round in 0..600 {
        let case = integer_case(&mut rng, round % 3 != 0, false);
        let (s, d) = (&case.snapshot, case.distances());
        let cycle = (0..case.n).any(|v| d[v][v] < Some(0));
        negative += usize::from(cycle);
        assert_eq!(
            negative_edge_cycle(s, "cost").unwrap(),
            cycle,
            "round {round}"
        );
        if cycle {
            let found = (0..case.n)
                .find_map(|v| find_negative_cycle(s, &name(v), "cost").unwrap())
                .unwrap();
            assert!(case.cost(&found) < 0, "round {round}: {found:?}");
            assert!(matches!(johnson(s, "cost"), Err(Error::NegativeCycle(_))));
            continue;
        }
        let paths = johnson(s, "cost").unwrap();
        for (u, row) in d.iter().enumerate() {
            let lengths = single_source_bellman_ford_path_length(s, &name(u), "cost").unwrap();
            for (v, want) in row.iter().enumerate() {
                let id = name(v);
                assert_eq!(lengths.get(id.as_str()).copied(), want.map(|x| x as f64));
                let path = paths[name(u).as_str()].get(id.as_str());
                assert_eq!(path.map(|p| case.cost(p)), *want, "round {round}");
                let path = bellman_ford_path(s, &name(u), &id, "cost").unwrap();
                assert_eq!(path.map(|p| case.cost(&p)), *want, "round {round}");
            }
        }
    }
    assert!((150..450).contains(&negative), "{negative}");
}

#[test]
fn dijkstra_and_spanning_forests_compare_large_integers_exactly() {
    let mut rng = Rng::new(0x2870);
    for round in 0..300 {
        let case = integer_case(&mut rng, round % 2 == 0, true);
        let (s, d) = (&case.snapshot, case.distances());
        for (u, row) in d.iter().enumerate() {
            for (v, want) in row.iter().enumerate() {
                let (a, b) = (name(u), name(v));
                let path = dijkstra_path(s, &a, &b, "cost").unwrap();
                assert_eq!(path.map(|p| case.cost(&p)), *want, "round {round}");
                assert_eq!(
                    dijkstra_path_length(s, &a, &b, "cost").unwrap(),
                    want.map(|x| x as f64)
                );
            }
            // Cutoffs compare with the exact lengths, too.
            for exponent in [0, 53, 54, 63, 64] {
                let cutoff = 2f64.powi(exponent);
                let got = single_source_dijkstra_path_length(s, &name(u), "cost", Some(cutoff));
                let got: Vec<String> = got.unwrap().keys().map(|v| v.to_string()).collect();
                let near = |&(_, d): &(usize, &Option<i128>)| d.is_some_and(|d| d <= 1 << exponent);
                let want: Vec<String> = row
                    .iter()
                    .enumerate()
                    .filter(near)
                    .map(|(v, _)| name(v))
                    .collect();
                assert_eq!(got, want, "round {round}, cutoff 2^{exponent}");
            }
        }
    }
    for _ in 0..300 {
        let case = integer_case(&mut rng, false, false);
        let edges: Vec<_> = case.edges.iter().filter(|e| e.0 != e.1).collect();
        // Every spanning forest, as the subsets of the largest acyclic size.
        let root = |parent: &[usize], mut x: usize| {
            while parent[x] != x {
                x = parent[x];
            }
            x
        };
        let mut totals: BTreeMap<u32, (i128, i128)> = BTreeMap::new();
        for mask in 0u32..1 << edges.len() {
            let mut parent: Vec<usize> = (0..case.n).collect();
            let mut picked = edges.iter().enumerate().filter(|(i, _)| mask >> i & 1 == 1);
            let mut total = 0;
            if picked.all(|(_, &&(u, v, c))| {
                let (a, b) = (root(&parent, u), root(&parent, v));
                parent[a] = b;
                total += c;
                a != b
            }) {
                let best = totals.entry(mask.count_ones()).or_insert((total, total));
                *best = (best.0.min(total), best.1.max(total));
            }
        }
        let (size, (least, most)) = totals.pop_last().unwrap();
        for (forest, want) in [
            (
                minimum_spanning_edges(&case.snapshot, "cost").unwrap(),
                least,
            ),
            (
                maximum_spanning_edges(&case.snapshot, "cost").unwrap(),
                most,
            ),
        ] {
            assert_eq!(forest.len(), size as usize);
            let total: i128 = forest
                .iter()
                .map(|(u, v, _)| case.cost(&[u.clone(), v.clone()]))
                .sum();
            assert_eq!(total, want);
        }
    }
}

/// A random graph with nonnegative costs around `2^53` beside small fractions, its exact costs in
/// halves.
fn mixed_case(rng: &mut Rng, directed: bool) -> Integers {
    let n = 2 + rng.below(6) as usize;
    let mut g = Graph::new(directed);
    g.add_nodes((0..n).map(name)).unwrap();
    let mut arcs = BTreeMap::new();
    for _ in 0..rng.below(14) {
        let (u, v) = (rng.below(n as u64) as usize, rng.below(n as u64) as usize);
        if arcs.contains_key(&(u, v)) {
            continue;
        }
        let (value, halves) = if rng.below(3) == 0 {
            let odd = [1, 3, (1 << 41) + 1][rng.below(3) as usize];
            (Value::Float(odd as f64 / 2.0), odd)
        } else {
            let whole = rng.pick(&LARGE[..3]).max(rng.pick(&LARGE[8..])).to_owned();
            let whole = if rng.below(2) == 0 { whole } else { 1 };
            (Value::Int(whole), 2 * i128::from(whole))
        };
        g.add_edge(&name(u), &name(v), 1).unwrap();
        g.set_edge_attr(&name(u), &name(v), "cost", value).unwrap();
        arcs.insert((u, v), halves);
        if !directed {
            arcs.insert((v, u), halves);
        }
    }
    Integers {
        n,
        arcs,
        edges: Vec::new(),
        snapshot: g.commit("mixed"),
    }
}

/// One fractional cost anywhere once made Dijkstra's algorithm add and compare floats everywhere.
#[test]
fn dijkstra_adds_large_integers_exactly_beside_fractions() {
    let big = 1i64 << 53;
    for (first, ones) in [(big + 1, 1), (big, 100)] {
        let mut g = Graph::directed();
        g.add_nodes((0..=ones + 1).map(name)).unwrap();
        g.add_edge("n0", "n1", first as u64).unwrap();
        g.add_edges((1..=ones).map(|i| (name(i), name(i + 1), 1)))
            .unwrap();
        g.add_nodes(["x", "y"]).unwrap();
        g.add_edge("x", "y", 1).unwrap();
        g.set_edge_attr("x", "y", "cost", Value::Float(0.5))
            .unwrap();
        let (s, end) = (g.commit("chain"), name(ones + 1));
        let want = (first + ones as i64) as f64;
        assert_eq!(
            bellman_ford_path_length(&s, "n0", &end, "cost"),
            Ok(Some(want))
        );
        assert_eq!(dijkstra_path_length(&s, "n0", &end, "cost"), Ok(Some(want)));
        for lengths in [
            single_source_dijkstra(&s, "n0", "cost", None).unwrap().0,
            single_source_dijkstra_path_length(&s, "n0", "cost", None).unwrap(),
            multi_source_dijkstra_path_length(&s, &["n0", "x"], "cost", None).unwrap(),
            all_pairs_dijkstra_path_length(&s, "cost", None).unwrap()["n0"].clone(),
        ] {
            assert_eq!(lengths[end.as_str()], want);
        }
    }
    let mut rng = Rng::new(0x540);
    for round in 0..400 {
        let case = mixed_case(&mut rng, round % 2 == 0);
        let s = &case.snapshot;
        // Whole numbers add up exactly and are rounded once; from the first fraction on, floats do.
        let reported = |path: &[Arc<str>]| {
            let costs = path.windows(2).map(|w| case.cost(w));
            costs.fold((Some(0), 0.0), |(whole, sum): (Option<i128>, f64), c| {
                let whole = whole.filter(|_| c % 2 == 0).map(|x| x + c);
                (
                    whole,
                    whole.map_or(sum + c as f64 / 2.0, |x| (x / 2) as f64),
                )
            })
        };
        for (u, row) in case.distances().iter().enumerate() {
            let source = name(u);
            let (lengths, paths) = single_source_dijkstra(s, &source, "cost", None).unwrap();
            let near = single_source_dijkstra_path_length(s, &source, "cost", Some(big as f64));
            let near = near.unwrap();
            for (v, want) in row.iter().enumerate() {
                let v = name(v);
                let path = paths.get(v.as_str());
                assert_eq!(path.map(|p| case.cost(p)), *want, "round {round}");
                assert_eq!(
                    lengths.get(v.as_str()).copied(),
                    path.map(|p| reported(p).1)
                );
                let path = dijkstra_path(s, &source, &v, "cost").unwrap();
                assert_eq!(path.as_ref().map(|p| case.cost(p)), *want, "round {round}");
                assert_eq!(
                    dijkstra_path_length(s, &source, &v, "cost").unwrap(),
                    path.map(|p| reported(&p).1)
                );
                assert_eq!(
                    near.contains_key(v.as_str()),
                    want.is_some_and(|d| d <= 2 * i128::from(big)),
                    "round {round}"
                );
            }
        }
    }
}

/// The cheapest of two parallel edges whose costs round to one float.
#[test]
fn the_cheapest_parallel_edge_is_chosen_by_exact_cost() {
    let n = 1i64 << 53;
    for (keys, costs) in [(["a", "b"], [n + 1, n]), (["a", "b"], [n, n + 1])] {
        for directed in [true, false] {
            let mut g = Graph::new_multi(directed);
            g.add_nodes(["x", "y"]).unwrap();
            for (key, cost) in keys.into_iter().zip(costs) {
                g.add_parallel_edge("x", "y", Some(key), 1, [("cost", Value::Int(cost))])
                    .unwrap();
            }
            if directed {
                // Together with a way back of -n: a cycle of cost 0, not 1 or a rounded one.
                g.add_parallel_edge("y", "x", None, 1, [("cost", Value::Int(-n))])
                    .unwrap();
            }
            let s = g.commit("parallel");
            assert!(!negative_edge_cycle(&s, "cost").unwrap());
            let mut w = s.branch();
            let (u, v) = if directed { ("y", "x") } else { ("x", "y") };
            w.add_parallel_edge(u, v, None, 1, [("cost", Value::Int(-n - 1))])
                .unwrap();
            assert!(negative_edge_cycle(&w.commit("cheaper"), "cost").unwrap());
        }
    }
}

/// The costs beside the rows of the compressed adjacency, in both directions.
#[test]
fn every_entry_of_the_adjacency_has_the_cost_of_its_arc() {
    for seed in 0..40 {
        let case = random_case(&mut Rng::new(seed), seed % 2 == 0, seed % 3 == 0);
        let csr = compressed_adjacency(&case.snapshot);
        let sides = [
            (false, csr.out_offsets(), csr.out_targets()),
            (true, csr.in_offsets(), csr.in_sources()),
        ];
        for (incoming, offsets, ends) in sides {
            let values = arc_values(&case.snapshot, "cost", incoming).unwrap();
            assert_eq!(values.len(), case.arcs.len(), "seed {seed}");
            for row in 0..case.n {
                for at in offsets[row]..offsets[row + 1] {
                    let end = ends[at] as usize;
                    let arc = if incoming { (end, row) } else { (row, end) };
                    assert_eq!(values[at], case.arcs[&arc], "seed {seed}: {arc:?}");
                }
            }
        }
    }
}

#[test]
fn integer_cutoffs_are_not_rounded() {
    // Units of 1 and of 1/2: 2^53 + 1 and 2^53 + 3 are no floats.
    for last in [1.0, 0.5] {
        let big = (1u64 << 53) + 1;
        let mut g = Graph::directed();
        g.add_nodes(["a", "b", "c"]).unwrap();
        g.add_edge("a", "b", big).unwrap();
        g.add_edge("b", "c", 1).unwrap();
        g.set_edge_attr("b", "c", "cost", last).unwrap();
        let s = g.commit("costs");
        for (cutoff, reached) in [(-1, 1), (0, 1), (big as i64 - 1, 1), (big as i64, 2)] {
            let cutoff = BigInt::from(cutoff);
            let got = single_source_dijkstra_path_length(&s, "a", "cost", cutoff.clone()).unwrap();
            assert_eq!(got.len(), reached, "{cutoff}");
        }
        for cutoff in [BigInt::from(big as i64 + 1), BigInt::from(i64::MAX)] {
            let got = single_source_dijkstra_path_length(&s, "a", "cost", cutoff).unwrap();
            assert_eq!(got.len(), 3);
        }
    }
}

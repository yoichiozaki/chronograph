//! Simple cycle enumeration of the algorithm library: acyclic regions are pruned, and the
//! Johnson and bounded searches agree with a brute-force enumeration, including `limit`.

use std::sync::mpsc;
use std::time::Duration;

use chronograph_core::algorithms::generators::path_graph;
use chronograph_core::algorithms::{all_topological_sorts, simple_cycles};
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

fn name(i: usize) -> String {
    format!("v{i:02}")
}

fn graph(directed: bool, n: usize, edges: &[(usize, usize)]) -> Snapshot {
    let mut g = if directed {
        Graph::directed()
    } else {
        Graph::undirected()
    };
    let names: Vec<String> = (0..n).map(name).collect();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    for &(u, v) in edges {
        g.add_edge(&names[u], &names[v], 1).unwrap();
    }
    g.commit("cycles")
}

/// Every pair `i < j` as an arc `i -> j`: many paths, no cycle.
fn complete_dag(offset: usize, n: usize) -> Vec<(usize, usize)> {
    (0..n)
        .flat_map(|i| (i + 1..n).map(move |j| (offset + i, offset + j)))
        .collect()
}

#[test]
fn acyclic_regions_are_never_enumerated() {
    let dag = graph(true, 30, &complete_dag(0, 30));
    for bound in [None, Some(5), Some(29), Some(30), Some(1000)] {
        let s = dag.clone();
        let got = in_time(move || simple_cycles(&s, bound, Some(1)).unwrap());
        assert!(got.is_empty(), "bound {bound:?}");
    }
    // A triangle feeding a large complete DAG, and one arc back from the DAG's last node into
    // the triangle, so one cycle runs through all of the DAG's sources and sinks.
    let mut edges = vec![(0, 1), (1, 2), (2, 0), (2, 3)];
    edges.extend(complete_dag(3, 40));
    let s = graph(true, 43, &edges);
    for bound in [None, Some(3), Some(42), Some(43)] {
        let s = s.clone();
        let got = in_time(move || simple_cycles(&s, bound, None).unwrap());
        let want: Vec<Vec<std::sync::Arc<str>>> =
            vec![["v00", "v01", "v02"].map(Into::into).to_vec()];
        assert_eq!(got, want, "bound {bound:?}");
    }
    // Undirected: a chain of 1000 triangles sharing cut nodes, then a path of 3000 nodes.
    let mut edges: Vec<(usize, usize)> = (0..1000)
        .flat_map(|k| {
            [
                (2 * k, 2 * k + 1),
                (2 * k + 1, 2 * k + 2),
                (2 * k, 2 * k + 2),
            ]
        })
        .collect();
    edges.extend((2000..5000).map(|i| (i, i + 1)));
    let s = graph(false, 5001, &edges);
    for (bound, cycles) in [
        (None, 1000),
        (Some(2), 0),
        (Some(3), 1000),
        (Some(4000), 1000),
    ] {
        let s = s.clone();
        let got = in_time(move || simple_cycles(&s, bound, None).unwrap());
        assert_eq!(got.len(), cycles, "bound {bound:?}");
        assert!(got.iter().all(|c| c.len() == 3));
    }
}

/// Every simple cycle by a plain depth-first search from each node `s` over the nodes after
/// it, in neighbor order: the order in which `simple_cycles` meets them, which `limit` keeps.
/// Undirected cycles are kept once (second node before the last), without the 2-cycles.
fn brute_force(
    directed: bool,
    n: usize,
    edges: &[(usize, usize)],
    bound: usize,
) -> Vec<Vec<usize>> {
    let mut adj = vec![Vec::new(); n];
    for &(u, v) in edges {
        adj[u].push(v);
        if !directed {
            adj[v].push(u);
        }
    }
    for list in &mut adj {
        list.sort_unstable();
        list.dedup();
    }
    fn walk(adj: &[Vec<usize>], path: &mut Vec<usize>, bound: usize, out: &mut Vec<Vec<usize>>) {
        let (s, v) = (path[0], path[path.len() - 1]);
        for &w in &adj[v] {
            if w == s && path.len() > 1 {
                out.push(path.clone());
            } else if w > s && !path.contains(&w) && path.len() < bound {
                path.push(w);
                walk(adj, path, bound, out);
                path.pop();
            }
        }
    }
    let mut out = Vec::new();
    for s in 0..n {
        if adj[s].contains(&s) {
            out.push(vec![s]);
        }
        walk(&adj, &mut vec![s], bound, &mut out);
    }
    out.retain(|c| directed || c.len() == 1 || (c.len() > 2 && c[1] < c[c.len() - 1]));
    out
}

#[test]
fn searches_match_brute_force_and_limit_order() {
    let mut state = 7u64;
    let mut next = move |k: u64| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) % k
    };
    let mut cases = 0;
    for round in 0..120 {
        let directed = round % 2 == 0;
        let n = 3 + (round % 7);
        let density = 2 + next(4);
        let mut edges = Vec::new();
        for u in 0..n {
            for v in 0..n {
                let pair = if directed { u != v } else { u < v };
                if (pair && next(density) == 0) || (u == v && next(8) == 0) {
                    edges.push((u, v));
                }
            }
        }
        let s = graph(directed, n, &edges);
        for bound in (1..=n + 1).map(Some).chain([None]) {
            let order = brute_force(directed, n, &edges, bound.unwrap_or(usize::MAX));
            let canon = |mut cycles: Vec<Vec<usize>>| -> Vec<Vec<std::sync::Arc<str>>> {
                for c in &mut cycles {
                    if !directed && c.len() > 2 && c[1] > c[c.len() - 1] {
                        c[1..].reverse();
                    }
                }
                cycles.sort_unstable();
                cycles
                    .into_iter()
                    .map(|c| c.into_iter().map(|i| name(i).into()).collect())
                    .collect()
            };
            assert_eq!(
                simple_cycles(&s, bound, None).unwrap(),
                canon(order.clone()),
                "{round} {bound:?}"
            );
            for limit in [1, 2, 3] {
                let first = order.iter().take(limit).cloned().collect();
                assert_eq!(
                    simple_cycles(&s, bound, Some(limit)).unwrap(),
                    canon(first),
                    "{round} {bound:?} limit {limit}"
                );
            }
            cases += usize::from(!order.is_empty());
        }
    }
    assert!(cases > 200, "{cases}");
}

#[test]
fn ten_of_factorially_many_orders() {
    let s = graph(true, 30, &[]);
    let orders = all_topological_sorts(&s, Some(10)).unwrap();
    assert_eq!(orders.len(), 10);
    assert!(orders.windows(2).all(|w| w[0] < w[1]));
    for order in orders {
        for (i, v) in order.iter().take(26).enumerate() {
            assert_eq!(v.as_ref(), name(i));
        }
    }
}

/// A chain has one topological order, however many are asked for. Every step once read the nodes
/// already placed: half a trillion of them here.
#[test]
fn topological_orders_of_a_chain_take_linear_steps() {
    let n = 1_000_000;
    let s = path_graph(n, true).unwrap();
    for limit in [Some(1), Some(2), None] {
        let s = s.clone();
        let orders = in_time(move || all_topological_sorts(&s, limit).unwrap());
        assert_eq!(orders.len(), 1);
        assert!(
            orders[0]
                .iter()
                .enumerate()
                .all(|(i, v)| **v == *i.to_string())
        );
    }
}

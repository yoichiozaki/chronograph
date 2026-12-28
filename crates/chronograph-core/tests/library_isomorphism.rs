//! Isomorphism of the algorithm library: the search keeps cursors, not candidate lists, so
//! graphs with many isolated nodes take linear space; without backtracking it takes nearly linear
//! time; and the results match brute force.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc;
use std::time::Duration;

use chronograph_core::algorithms::generators::{empty_graph, path_graph, star_graph};
use chronograph_core::algorithms::{
    all_isomorphisms, find_isomorphism, is_isomorphic, subgraph_isomorphisms,
};
use chronograph_core::{Graph, Snapshot};
use common::ONE_IN;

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

fn graph(directed: bool, names: &[String], edges: &[(usize, usize, u64)]) -> Snapshot {
    let mut g = if directed {
        Graph::directed()
    } else {
        Graph::undirected()
    };
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    g.add_edges(edges.iter().map(|&(u, v, w)| (&*names[u], &*names[v], w)))
        .unwrap();
    g.commit("isomorphism")
}

#[test]
fn isolated_nodes_take_linear_space() {
    let n = 300_000;
    let s = empty_graph(n, false).unwrap();
    let (a, b) = (s.clone(), s.clone());
    assert!(in_time(move || is_isomorphic(&a, &b, false).unwrap()));
    let (a, b) = (s.clone(), s.clone());
    let map = in_time(move || find_isomorphism(&a, &b, false).unwrap()).unwrap();
    assert_eq!(map.len(), n);
    assert!(map.iter().all(|(u, x)| u == x));
    let (a, b) = (s.clone(), s.clone());
    let first = in_time(move || all_isomorphisms(&a, &b, false, Some(1)).unwrap());
    assert_eq!(first, vec![map]);
    for induced in [true, false] {
        let (a, b) = (s.clone(), s.clone());
        let found =
            in_time(move || subgraph_isomorphisms(&a, &b, induced, false, Some(1)).unwrap());
        assert_eq!(found.len(), 1);
    }
    // A path among many isolated nodes, against a copy under other names.
    let names: Vec<String> = (0..n).map(|i| format!("a{i:06}")).collect();
    let other: Vec<String> = (0..n).map(|i| format!("b{:06}", n - 1 - i)).collect();
    let path: Vec<(usize, usize, u64)> = (0..19).map(|i| (i, i + 1, 1)).collect();
    let (a, b) = (graph(false, &names, &path), graph(false, &other, &path));
    let map = in_time(move || find_isomorphism(&a, &b, false).unwrap()).unwrap();
    assert_eq!(map.len(), n);
}

/// Nothing here needs backtracking. Yet every leaf of a star was compared with all others when it
/// was ordered and read all neighbors of the hub before its candidate, and a path took a round of
/// recoloring for every node of its half.
#[test]
fn first_matches_take_nearly_linear_time() {
    let n = 200_000 / ONE_IN;
    // The edges of a tree in heap order, among nodes shuffled by an affine map.
    let mixed = |i: usize| (i * 7919 + 13) % n;
    let names: Vec<String> = (0..n).map(|i| format!("{i:06}")).collect();
    let tree = |place: &dyn Fn(usize) -> usize| {
        let edges: Vec<_> = (1..n).map(|i| (place((i - 1) / 2), place(i), 1)).collect();
        graph(false, &names, &edges)
    };
    let star = star_graph(n).unwrap();
    for (a, b) in [
        (star.clone(), star.clone()),
        (path_graph(n, false).unwrap(), path_graph(n, false).unwrap()),
        (path_graph(n, true).unwrap(), path_graph(n, true).unwrap()),
        (tree(&|i| i), tree(&mixed)),
    ] {
        let (from, to) = (a.clone(), b.clone());
        let map = in_time(move || find_isomorphism(&from, &to, true).unwrap()).unwrap();
        assert_eq!(map.len(), a.node_count());
        for (u, v, w) in a.edges() {
            assert_eq!(b.weight(&map[&u], &map[&v]).unwrap(), w);
        }
    }
    // The hub of a larger star and the leaves in ID order.
    let larger = star_graph(n + 1000).unwrap();
    for induced in [true, false] {
        let (host, pattern) = (larger.clone(), star.clone());
        let search = move || subgraph_isomorphisms(&host, &pattern, induced, false, Some(1));
        let found = in_time(search).unwrap();
        assert_eq!(found.len(), 1);
        let leaves: Vec<_> = found[0].values().skip(1).collect();
        assert_eq!((&*found[0]["0"], leaves.len()), ("0", n));
        assert!(leaves.is_sorted());
    }
}

/// An adjacency matrix: the edge weights, 0 without an edge.
type Matrix = Vec<Vec<u64>>;

/// Every injective map from the pattern's nodes to the host's that keeps edges and their weights
/// (all of them among the image when `induced`); isomorphisms when the sizes are equal and
/// `induced`.
fn brute_force(p: &Matrix, h: &Matrix, induced: bool) -> BTreeSet<Vec<usize>> {
    fn extend(
        p: &Matrix,
        h: &Matrix,
        induced: bool,
        map: &mut Vec<usize>,
        out: &mut BTreeSet<Vec<usize>>,
    ) {
        let u = map.len();
        if u == p.len() {
            out.insert(map.clone());
            return;
        }
        for x in 0..h.len() {
            if map.contains(&x) {
                continue;
            }
            map.push(x);
            let ok = (0..=u).all(|v| {
                let y = map[v];
                let (pe, he) = ((p[u][v], p[v][u]), (h[x][y], h[y][x]));
                if induced {
                    pe == he
                } else {
                    (pe.0 == 0 || pe.0 == he.0) && (pe.1 == 0 || pe.1 == he.1)
                }
            });
            if ok {
                extend(p, h, induced, map, out);
            }
            map.pop();
        }
    }
    let mut out = BTreeSet::new();
    extend(p, h, induced, &mut Vec::new(), &mut out);
    out
}

#[test]
fn searches_match_brute_force() {
    let mut state = 11u64;
    let mut next = move |k: u64| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) % k
    };
    let mut random = |directed: bool, n: usize, density: u64, weights: u64| -> Matrix {
        let mut adj = vec![vec![0; n]; n];
        for u in 0..n {
            for v in 0..n {
                if (directed || u <= v) && next(density) == 0 {
                    adj[u][v] = 1 + next(weights);
                    if !directed {
                        adj[v][u] = adj[u][v];
                    }
                }
            }
        }
        adj
    };
    let snapshot = |directed: bool, adj: &Matrix, prefix: &str| -> Snapshot {
        let names: Vec<String> = (0..adj.len()).map(|i| format!("{prefix}{i}")).collect();
        let edges: Vec<(usize, usize, u64)> = (0..adj.len())
            .flat_map(|u| (0..adj.len()).map(move |v| (u, v, adj[u][v])))
            .filter(|&(u, v, w)| w > 0 && (directed || u <= v))
            .collect();
        graph(directed, &names, &edges)
    };
    let plain = |adj: &Matrix| -> Matrix {
        let row = |row: &Vec<u64>| row.iter().map(|&w| w.min(1)).collect();
        adj.iter().map(row).collect()
    };
    let mapped = |found: &[BTreeMap<std::sync::Arc<str>, std::sync::Arc<str>>]| {
        let maps: BTreeSet<Vec<usize>> = found
            .iter()
            .map(|m| m.values().map(|x| x[1..].parse().unwrap()).collect())
            .collect();
        assert_eq!(maps.len(), found.len(), "a map was reported twice");
        maps
    };
    let mut nonempty = 0;
    for round in 0..600 {
        let directed = round % 2 == 0;
        let weighted = round % 4 < 2;
        let n = 1 + round % 6;
        let host = random(directed, n, 2 + (round as u64 % 3), 2);
        // Isomorphisms between the host and a copy with the nodes reversed.
        let flipped: Matrix = (0..n)
            .map(|u| (0..n).map(|v| host[n - 1 - u][n - 1 - v]).collect())
            .collect();
        let (a, b) = (
            snapshot(directed, &flipped, "p"),
            snapshot(directed, &host, "h"),
        );
        let want = if weighted {
            brute_force(&flipped, &host, true)
        } else {
            brute_force(&plain(&flipped), &plain(&host), true)
        };
        let all = all_isomorphisms(&a, &b, weighted, None).unwrap();
        assert_eq!(mapped(&all), want);
        assert!(is_isomorphic(&a, &b, weighted).unwrap());
        for limit in [0, 1, 3] {
            let some = all_isomorphisms(&a, &b, weighted, Some(limit)).unwrap();
            assert_eq!(some, all[..limit.min(all.len())]);
        }
        // Embeddings of a smaller random pattern.
        let pattern = random(directed, 1 + round % 4, 3, 2);
        let pa = snapshot(directed, &pattern, "p");
        for induced in [true, false] {
            let want = if weighted {
                brute_force(&pattern, &host, induced)
            } else {
                brute_force(&plain(&pattern), &plain(&host), induced)
            };
            let got = subgraph_isomorphisms(&b, &pa, induced, weighted, None).unwrap();
            nonempty += usize::from(!got.is_empty());
            assert_eq!(mapped(&got), want, "{round} {induced}");
        }
    }
    assert!(nonempty > 200, "{nonempty}");
}

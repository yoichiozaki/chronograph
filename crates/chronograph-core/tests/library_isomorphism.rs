//! Isomorphism of the algorithm library: the search keeps cursors, not candidate lists, so
//! graphs with many isolated nodes take linear space, and the results match brute force.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc;
use std::time::Duration;

use chronograph_core::algorithms::generators::empty_graph;
use chronograph_core::algorithms::{
    all_isomorphisms, find_isomorphism, is_isomorphic, subgraph_isomorphisms,
};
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

fn graph(directed: bool, names: &[String], edges: &[(usize, usize)]) -> Snapshot {
    let mut g = if directed {
        Graph::directed()
    } else {
        Graph::undirected()
    };
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    for &(u, v) in edges {
        g.add_edge(&names[u], &names[v], 1).unwrap();
    }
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
    let path: Vec<(usize, usize)> = (0..19).map(|i| (i, i + 1)).collect();
    let (a, b) = (graph(false, &names, &path), graph(false, &other, &path));
    let map = in_time(move || find_isomorphism(&a, &b, false).unwrap()).unwrap();
    assert_eq!(map.len(), n);
}

/// Every injective map from the pattern's nodes to the host's that keeps edges (all of them
/// among the image when `induced`); isomorphisms when the sizes are equal and `induced`.
fn brute_force(p: &[Vec<bool>], h: &[Vec<bool>], induced: bool) -> BTreeSet<Vec<usize>> {
    fn extend(
        p: &[Vec<bool>],
        h: &[Vec<bool>],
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
                    (!pe.0 || he.0) && (!pe.1 || he.1)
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
    let mut random = |directed: bool, n: usize, density: u64| -> Vec<Vec<bool>> {
        let mut adj = vec![vec![false; n]; n];
        for u in 0..n {
            for v in 0..n {
                if (directed || u <= v) && next(density) == 0 {
                    adj[u][v] = true;
                    adj[v][u] |= !directed;
                }
            }
        }
        adj
    };
    let snapshot = |directed: bool, adj: &[Vec<bool>], prefix: &str| -> Snapshot {
        let names: Vec<String> = (0..adj.len()).map(|i| format!("{prefix}{i}")).collect();
        let edges: Vec<(usize, usize)> = (0..adj.len())
            .flat_map(|u| (0..adj.len()).map(move |v| (u, v)))
            .filter(|&(u, v)| adj[u][v] && (directed || u <= v))
            .collect();
        graph(directed, &names, &edges)
    };
    let mapped = |found: Vec<BTreeMap<std::sync::Arc<str>, std::sync::Arc<str>>>| {
        found
            .into_iter()
            .map(|m| m.values().map(|x| x[1..].parse().unwrap()).collect())
            .collect::<BTreeSet<Vec<usize>>>()
    };
    let mut nonempty = 0;
    for round in 0..300 {
        let directed = round % 2 == 0;
        let n = 1 + round % 6;
        let host = random(directed, n, 2 + (round as u64 % 3));
        // Isomorphisms between the host and a copy with the nodes reversed.
        let flipped: Vec<Vec<bool>> = (0..n)
            .map(|u| (0..n).map(|v| host[n - 1 - u][n - 1 - v]).collect())
            .collect();
        let (a, b) = (
            snapshot(directed, &flipped, "p"),
            snapshot(directed, &host, "h"),
        );
        let want = brute_force(&flipped, &host, true);
        assert_eq!(mapped(all_isomorphisms(&a, &b, false, None).unwrap()), want);
        assert!(is_isomorphic(&a, &b, false).unwrap());
        // Embeddings of a smaller random pattern.
        let pattern = random(directed, 1 + round % 4, 3);
        let pa = snapshot(directed, &pattern, "p");
        for induced in [true, false] {
            let want = brute_force(&pattern, &host, induced);
            let got = subgraph_isomorphisms(&b, &pa, induced, false, None).unwrap();
            nonempty += usize::from(!got.is_empty());
            assert_eq!(mapped(got), want, "{round} {induced}");
        }
    }
    assert!(nonempty > 100, "{nonempty}");
}

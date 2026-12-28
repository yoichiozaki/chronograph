//! Spectral measures of the algorithm library: resistance distances, Laplacian eigenpairs and
//! Kemeny's constant at any weight scale, Laplacians with self-loops, orders of tied nodes and
//! matrix exponentials.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use chronograph_core::algorithms::generators::path_graph;
use chronograph_core::algorithms::{
    NodeMap, TspMethod, adamic_adar_index, adjacency_spectrum, algebraic_connectivity,
    all_pairs_bellman_ford_path_length, all_pairs_dijkstra_path_length, all_pairs_shortest_path,
    all_pairs_shortest_path_length, christofides, common_neighbor_centrality, communicability,
    communicability_betweenness_centrality, effective_graph_resistance, estrada_index,
    fiedler_vector, floyd_warshall, greedy_tsp, harmonic_function, johnson, kamada_kawai_layout,
    kemeny_constant, laplacian_spectrum, local_and_global_consistency, maximum_independent_set,
    non_edges, number_of_spanning_trees, resistance_distance, simrank_similarity, spectral_layout,
    spectral_ordering, spring_layout, subgraph_centrality, traveling_salesman_problem,
};
use chronograph_core::cancel::{self, CancelToken};
use chronograph_core::{Error, Graph, Rational, Snapshot};

use common::Rng;

fn undirected(nodes: &[String], edges: &[(String, String, u64)]) -> Snapshot {
    let mut g = Graph::undirected();
    g.add_nodes(nodes.iter().map(String::as_str)).unwrap();
    g.add_edges(edges.iter().map(|(u, v, w)| (u.as_str(), v.as_str(), *w)))
        .unwrap();
    g.commit("input")
}

fn assert_close(got: f64, want: f64, rel: f64) {
    assert!(
        (got - want).abs() <= rel * want.abs(),
        "got {got:e}, want {want:e}"
    );
}

fn names(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("v{i}")).collect()
}

/// Mixed resistor values: the Laplacian's small eigenvalues lie far below the rounding error
/// of its large ones, so no eigenvalue cutoff can separate them from the zero mode.
const MIXED: [u64; 6] = [1, 1 << 60, 3, 1 << 31, 12345, (1 << 63) + 1];

#[test]
fn single_resistors_keep_their_value_at_every_scale() {
    for w in [
        1,
        3,
        1 << 20,
        1 << 40,
        1 << 44,
        1 << 53,
        (1 << 63) + 1,
        u64::MAX,
    ] {
        let s = undirected(&names(2), &[("v0".into(), "v1".into(), w)]);
        assert_close(
            resistance_distance(&s, "v0", "v1", true).unwrap(),
            w as f64,
            1e-15,
        );
        assert_close(
            resistance_distance(&s, "v1", "v0", true).unwrap(),
            w as f64,
            1e-15,
        );
        assert_close(
            effective_graph_resistance(&s, true).unwrap(),
            w as f64,
            1e-15,
        );
    }
}

/// Paths (resistors in series), stars and cycles (two series arcs in parallel) have closed
/// forms; checks every pair and the pair sum, at three weight scales.
#[test]
fn mixed_scales_match_closed_forms_and_the_pair_sum() {
    let n = MIXED.len();
    let ids = names(n + 1);
    for scale in [1u64, 2, 3] {
        let w: Vec<u64> = MIXED.iter().map(|&x| x.saturating_mul(scale)).collect();
        let wf: Vec<f64> = w.iter().map(|&x| x as f64).collect();
        // Path v0 - v1 - ... - vn with resistors w[i] between vi and vi+1.
        let path: Vec<(String, String, u64)> = (0..n)
            .map(|i| (ids[i].clone(), ids[i + 1].clone(), w[i]))
            .collect();
        let s = undirected(&ids, &path);
        let mut total = 0.0;
        for i in 0..=n {
            for j in i + 1..=n {
                let want: f64 = wf[i..j].iter().sum();
                assert_close(
                    resistance_distance(&s, &ids[i], &ids[j], true).unwrap(),
                    want,
                    1e-12,
                );
                total += want;
            }
        }
        assert_close(effective_graph_resistance(&s, true).unwrap(), total, 1e-12);
        // Star with center vn and leaves v0..v(n-1), plus a heavy self-loop at the center.
        let mut star: Vec<(String, String, u64)> = (0..n)
            .map(|i| (ids[n].clone(), ids[i].clone(), w[i]))
            .collect();
        star.push((ids[n].clone(), ids[n].clone(), u64::MAX));
        let s = undirected(&ids, &star);
        let mut total = 0.0;
        for i in 0..n {
            assert_close(
                resistance_distance(&s, &ids[i], &ids[n], true).unwrap(),
                wf[i],
                1e-12,
            );
            total += wf[i];
            for j in i + 1..n {
                let want = wf[i] + wf[j];
                assert_close(
                    resistance_distance(&s, &ids[j], &ids[i], true).unwrap(),
                    want,
                    1e-12,
                );
                total += want;
            }
        }
        assert_close(effective_graph_resistance(&s, true).unwrap(), total, 1e-12);
        // Cycle v0 - ... - v(n-1) - v0 with resistors w[i] between vi and v(i+1 mod n).
        let cycle: Vec<(String, String, u64)> = (0..n)
            .map(|i| (ids[i].clone(), ids[(i + 1) % n].clone(), w[i]))
            .collect();
        let s = undirected(&ids[..n], &cycle);
        let mut total = 0.0;
        for i in 0..n {
            for j in i + 1..n {
                let arc: f64 = wf[i..j].iter().sum();
                let other: f64 = wf[j..].iter().chain(&wf[..i]).sum();
                let want = arc * other / (arc + other);
                assert_close(
                    resistance_distance(&s, &ids[i], &ids[j], true).unwrap(),
                    want,
                    1e-12,
                );
                total += want;
            }
        }
        assert_close(effective_graph_resistance(&s, true).unwrap(), total, 1e-12);
    }
}

#[test]
fn unweighted_resistances_ignore_weights() {
    let ids = names(6);
    let cycle: Vec<(String, String, u64)> = (0..6)
        .map(|i| {
            (
                ids[i].clone(),
                ids[(i + 1) % 6].clone(),
                [1 << 60, 0, 5, 1, 9, 2][i],
            )
        })
        .collect();
    let s = undirected(&ids, &cycle);
    // Two paths of 2 and 4 unit resistors in parallel.
    assert_close(
        resistance_distance(&s, "v0", "v2", false).unwrap(),
        8.0 / 6.0,
        1e-14,
    );
    // The Kirchhoff index of the n-cycle is (n^3 - n) / 12.
    assert_close(
        effective_graph_resistance(&s, false).unwrap(),
        210.0 / 12.0,
        1e-14,
    );
}

/// The unnormalized Laplacian of `edges` over `ids`, built from off-diagonal sums only.
fn oracle_laplacian(ids: &[String], edges: &[(String, String, u64)]) -> Vec<Vec<f64>> {
    let n = ids.len();
    let at = |x: &String| ids.iter().position(|y| y == x).unwrap();
    let mut l = vec![vec![0.0; n]; n];
    for (u, v, w) in edges {
        let (i, j) = (at(u), at(v));
        if i != j {
            l[i][j] -= *w as f64;
            l[j][i] -= *w as f64;
            l[i][i] += *w as f64;
            l[j][j] += *w as f64;
        }
    }
    l
}

/// Self-loops cancel in `D - A`: a large loop must not round the rest of its row away.
#[test]
fn self_loops_leave_the_laplacian_unchanged() {
    let ids = names(4);
    let chain: Vec<(String, String, u64)> = [(0, 1, 3), (1, 2, 5), (2, 3, 7)]
        .iter()
        .map(|&(i, j, w)| (ids[i].clone(), ids[j].clone(), w))
        .collect();
    let plain = undirected(&ids, &chain);
    for big in [1u64 << 54, 1 << 60, u64::MAX] {
        // Two nodes: [[1, -1], [-1, 1]] with eigenvalues 0 and 2.
        let pair = vec![
            (ids[0].clone(), ids[0].clone(), big),
            (ids[0].clone(), ids[1].clone(), 1),
        ];
        let s = undirected(&ids[..2], &pair);
        let spectrum = laplacian_spectrum(&s, true, false).unwrap();
        assert!(
            spectrum[0].abs() < 1e-12 && (spectrum[1] - 2.0).abs() < 1e-12,
            "{spectrum:?}"
        );
        assert!((algebraic_connectivity(&s, true, false).unwrap() - 2.0).abs() < 1e-12);
        let x = fiedler_vector(&s, true, false).unwrap();
        let h = std::f64::consts::FRAC_1_SQRT_2;
        assert!(
            (x["v0"] - h).abs() < 1e-12 && (x["v1"] + h).abs() < 1e-12,
            "{x:?}"
        );

        let mut looped = chain.clone();
        looped.push((ids[1].clone(), ids[1].clone(), big));
        looped.push((ids[3].clone(), ids[3].clone(), big));
        let s = undirected(&ids, &looped);
        let want = laplacian_spectrum(&plain, true, false).unwrap();
        let got = laplacian_spectrum(&s, true, false).unwrap();
        for (a, b) in got.iter().zip(&want) {
            assert!((a - b).abs() < 1e-9, "{got:?} != {want:?}");
        }
        let lambda = algebraic_connectivity(&s, true, false).unwrap();
        assert!((lambda - want[1]).abs() < 1e-9);
        let x = fiedler_vector(&s, true, false).unwrap();
        let l = oracle_laplacian(&ids, &looped);
        for (i, row) in l.iter().enumerate() {
            let lx: f64 = row.iter().zip(&ids).map(|(a, id)| a * x[id.as_str()]).sum();
            assert!(
                (lx - lambda * x[ids[i].as_str()]).abs() < 1e-9,
                "residual in row {i}"
            );
        }
        assert_eq!(
            spectral_ordering(&s, true, false).unwrap(),
            spectral_ordering(&plain, true, false).unwrap()
        );
    }
}

fn path(n: usize) -> (Vec<String>, Snapshot) {
    let ids = names(n);
    let edges: Vec<(String, String, u64)> = (1..n)
        .map(|i| (ids[i - 1].clone(), ids[i].clone(), 1))
        .collect();
    let s = undirected(&ids, &edges);
    (ids, s)
}

/// `exp(A)` of a 0/1 matrix by its plain Taylor series: every term is nonnegative, so each
/// entry is accurate (an oracle independent of the scaling and squaring under test).
fn taylor_exp(a: &[Vec<f64>]) -> Vec<Vec<f64>> {
    let n = a.len();
    let mut sum: Vec<Vec<f64>> = (0..n)
        .map(|i| (0..n).map(|j| f64::from(u8::from(i == j))).collect())
        .collect();
    let mut term = sum.clone();
    for k in 1..160 {
        let mut next = vec![vec![0.0; n]; n];
        for i in 0..n {
            for t in 0..n {
                if term[i][t] != 0.0 {
                    for j in 0..n {
                        next[i][j] += term[i][t] * a[t][j];
                    }
                }
            }
        }
        for row in &mut next {
            row.iter_mut().for_each(|x| *x /= k as f64);
        }
        for i in 0..n {
            for j in 0..n {
                sum[i][j] += next[i][j];
            }
        }
        term = next;
    }
    sum
}

fn path_adjacency(n: usize) -> Vec<Vec<f64>> {
    (0..n)
        .map(|i| {
            (0..n)
                .map(|j| f64::from(u8::from(i.abs_diff(j) == 1)))
                .collect()
        })
        .collect()
}

/// The ends of a 28-node path communicate through one walk of 27 steps (about 1 / 27!); an
/// eigen-decomposition loses such entries in cancellation.
#[test]
fn communicability_keeps_tiny_entries_between_distant_nodes() {
    for n in [22, 28, 40] {
        let (ids, s) = path(n);
        let got = communicability(&s).unwrap();
        let want = taylor_exp(&path_adjacency(n));
        for i in 0..n {
            for j in 0..n {
                let x = got[ids[i].as_str()][ids[j].as_str()];
                assert!(x > 0.0, "exp(A)[{i}][{j}] = {x:e}");
                assert_close(x, want[i][j], 1e-10);
            }
        }
    }
}

#[test]
fn communicability_betweenness_shares_stay_in_range_on_long_paths() {
    for n in [12, 20, 28] {
        let (ids, s) = path(n);
        let got = communicability_betweenness_centrality(&s).unwrap();
        let a = path_adjacency(n);
        let full = taylor_exp(&a);
        let scale = 1.0 / ((n as f64 - 1.0).powi(2) - (n as f64 - 1.0));
        for r in 0..n {
            let mut cut = a.clone();
            for x in 0..n {
                cut[r][x] = 0.0;
                cut[x][r] = 0.0;
            }
            let without = taylor_exp(&cut);
            let mut want = 0.0;
            for p in 0..n {
                for q in 0..n {
                    if p != q && p != r && q != r {
                        want += (full[p][q] - without[p][q]) / full[p][q];
                    }
                }
            }
            let x = got[ids[r].as_str()];
            assert!((0.0..=1.0).contains(&x), "score of {r}: {x}");
            assert!(
                (x - want * scale).abs() < 1e-9,
                "score of {r}: {x} != {}",
                want * scale
            );
            let mirror = got[ids[n - 1 - r].as_str()];
            assert!(
                (x - mirror).abs() <= 1e-12 * x.max(1e-300),
                "{x} != {mirror}"
            );
        }
    }
}

/// Zero weights are transitions that never happen: such walks are not irreducible and once
/// gave 1.0 (two nodes joined by weight 0) or infinity (two closed classes).
#[test]
fn kemeny_constant_needs_an_irreducible_walk() {
    let ids = names(4);
    let edges = |list: &[(usize, usize, u64)]| -> Vec<(String, String, u64)> {
        list.iter()
            .map(|&(u, v, w)| (ids[u].clone(), ids[v].clone(), w))
            .collect()
    };
    let zero = undirected(&ids[..2], &edges(&[(0, 1, 0)]));
    let split = undirected(&ids, &edges(&[(0, 1, 1), (1, 2, 0), (2, 3, 1)]));
    let looped = undirected(&ids[..2], &edges(&[(0, 1, 0), (0, 0, 5), (1, 1, 5)]));
    for s in [&zero, &split, &looped] {
        assert!(matches!(
            kemeny_constant(s, true),
            Err(chronograph_core::Error::NotConnected(_))
        ));
        // Without weights every edge is a transition.
        assert!(kemeny_constant(s, false).unwrap().is_finite());
    }
    assert_close(kemeny_constant(&zero, false).unwrap(), 0.5, 1e-12);
    // A weighted path a - b - c: D^-1/2 A D^-1/2 has eigenvalues 1, 0 and -1.
    let path = undirected(&ids[..3], &edges(&[(0, 1, 2), (1, 2, 2)]));
    assert_close(kemeny_constant(&path, true).unwrap(), 1.0 + 0.5, 1e-12);
    let single = undirected(&ids[..1], &[]);
    assert_eq!(kemeny_constant(&single, true).unwrap(), 0.0);
}

/// An undirected graph on `v0, ..., v(n-1)`.
fn weighted(n: usize, edges: &[(usize, usize, u64)]) -> Snapshot {
    let ids = names(n);
    let edges: Vec<(String, String, u64)> = edges
        .iter()
        .map(|&(u, v, w)| (ids[u].clone(), ids[v].clone(), w))
        .collect();
    undirected(&ids, &edges)
}

/// The coordinates of `v0, v1, ...`.
fn coordinates(x: &NodeMap<f64>) -> Vec<f64> {
    (0..x.len()).map(|i| x[format!("v{i}").as_str()]).collect()
}

/// Every order of `0..n`.
fn permutations(n: usize) -> Vec<Vec<usize>> {
    let mut out = vec![vec![]];
    for i in 0..n {
        out = out
            .iter()
            .flat_map(|p: &Vec<usize>| {
                (0..=p.len()).map(move |at| {
                    let mut q = p.clone();
                    q.insert(at, i);
                    q
                })
            })
            .collect();
    }
    out
}

/// Two heavy pairs and a unit bridge, `a - b - c - d`. The Laplacian's eigenvectors are
/// symmetric or antisymmetric, so both spectra are roots of quadratic equations. The rounded
/// matrix once gave a connectivity of 2,048 for `w = 2^63` and a vector with the sum 1.4.
#[test]
fn a_light_bridge_between_heavy_pairs_decides_the_connectivity() {
    for k in 0..64 {
        let w = 2f64.powi(k);
        let root = (w * w + 1.0).sqrt();
        let lambda = 2.0 * w / (w + 1.0 + root);
        for at in permutations(4) {
            let path = [(0, 1, 1 << k), (1, 2, 1), (2, 3, 1 << k)];
            let s = weighted(4, &path.map(|(u, v, w)| (at[u], at[v], w)));
            assert_close(
                algebraic_connectivity(&s, true, false).unwrap(),
                lambda,
                1e-14,
            );
            let normalized = algebraic_connectivity(&s, true, true).unwrap();
            assert_close(normalized, 1.0 / (w + 1.0), 1e-14);
            let spectrum = laplacian_spectrum(&s, true, false).unwrap();
            assert_eq!(spectrum[0], 0.0);
            for (got, want) in spectrum[1..].iter().zip([lambda, 2.0 * w, w + 1.0 + root]) {
                assert_close(*got, want, 1e-14);
            }
            let x = coordinates(&fiedler_vector(&s, true, false).unwrap());
            assert!((x.iter().map(|x| x * x).sum::<f64>() - 1.0).abs() < 1e-14);
            assert!(x.iter().sum::<f64>().abs() < 1e-14, "2^{k}: {x:?}");
            let quotient: f64 = path
                .iter()
                .map(|&(u, v, w)| w as f64 * (x[at[u]] - x[at[v]]).powi(2))
                .sum();
            assert_close(quotient, lambda, 1e-12);
            // The equation of the first node: w (x_a - x_b) = lambda x_a.
            let ratio = x[at[1]] / x[at[0]];
            assert!((ratio - (1.0 - lambda / w)).abs() < 1e-14, "2^{k}: {x:?}");
            assert!((x[at[0]] + x[at[3]]).abs() < 1e-14 && x[0] > 0.0);
        }
    }
}

/// Weights over the whole range of `u64`, some of them 0, and self-loops.
fn mixed_edges(rng: &mut Rng, n: usize) -> Vec<(usize, usize, u64)> {
    let mut edges = Vec::new();
    for u in 0..n {
        for v in u..n {
            if rng.below(3) > 0 {
                let w = rng.next_u64() >> rng.below(64);
                edges.push((u, v, if rng.below(8) == 0 { 0 } else { w }));
            }
        }
    }
    edges
}

/// The number of eigenvalues below `x` of the Laplacian, or of the normalized one: by
/// Sylvester's law of inertia the negative pivots of `D - A - x I`, or of `D - A - x diag(d)`,
/// in exact arithmetic.
fn eigenvalues_below(n: usize, edges: &[(usize, usize, u64)], normalized: bool, x: f64) -> usize {
    let x = Rational::from_f64(x).unwrap();
    let mut m = vec![vec![Rational::zero(); n]; n];
    let mut degree = vec![Rational::zero(); n];
    for &(u, v, w) in edges {
        let w = Rational::from(w);
        degree[u] = &degree[u] + &w;
        if u != v {
            degree[v] = &degree[v] + &w;
            m[u][u] = &m[u][u] + &w;
            m[v][v] = &m[v][v] + &w;
            m[u][v] = &m[u][v] - &w;
            m[v][u] = &m[v][u] - &w;
        }
    }
    for i in 0..n {
        let shift = if normalized {
            &x * &degree[i]
        } else {
            x.clone()
        };
        m[i][i] = &m[i][i] - &shift;
    }
    let mut negative = 0;
    for p in 0..n {
        let pivot = m[p][p].clone();
        if pivot.is_zero() {
            // A node without weight, an eigenvalue 0 of the normalized matrix.
            assert!(normalized && degree[p].is_zero());
            negative += 1;
            continue;
        }
        negative += usize::from(pivot.is_negative());
        for i in p + 1..n {
            let factor = &m[i][p] / &pivot;
            for j in p + 1..n {
                m[i][j] = &m[i][j] - &(&factor * &m[p][j]);
            }
        }
    }
    negative
}

/// The parts that edges of positive weight make, each sorted, in order of their first node.
fn parts(n: usize, edges: &[(usize, usize, u64)]) -> Vec<Vec<usize>> {
    let mut part: Vec<usize> = (0..n).collect();
    for _ in 0..n {
        for &(u, v, w) in edges {
            if w > 0 {
                let least = part[u].min(part[v]);
                (part[u], part[v]) = (least, least);
            }
        }
    }
    let mut out: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (v, &p) in part.iter().enumerate() {
        out.entry(p).or_default().push(v);
    }
    out.into_values().collect()
}

#[test]
fn laplacian_eigenvalues_are_exact_to_twelve_digits_at_any_scale() {
    let mut rng = Rng::new(288);
    let mut split = 0;
    for round in 0..80 {
        let n = 2 + round % 5;
        let edges = mixed_edges(&mut rng, n);
        let s = weighted(n, &edges);
        let components = parts(n, &edges).len();
        split += usize::from(components > 1);
        for normalized in [false, true] {
            let spectrum = laplacian_spectrum(&s, true, normalized).unwrap();
            assert_eq!(spectrum.len(), n);
            let zeros = spectrum.iter().filter(|&&x| x == 0.0).count();
            assert_eq!(zeros, components, "{edges:?}: {spectrum:?}");
            for (i, &x) in spectrum.iter().enumerate().skip(components) {
                let below = |x| eigenvalues_below(n, &edges, normalized, x);
                let bounds = (below(x * (1.0 - 1e-12)), below(x * (1.0 + 1e-12)));
                assert!(bounds.0 <= i && i < bounds.1, "{edges:?}: {spectrum:?}");
            }
            let connectivity = algebraic_connectivity(&s, true, normalized).unwrap();
            assert_eq!(connectivity, spectrum[1]);
        }
    }
    assert!((10..70).contains(&split), "{split}");
}

/// Edges of weight 0 add nothing to the weighted Laplacian, so they connect nothing.
#[test]
fn zero_weight_edges_do_not_connect_a_weighted_graph() {
    let bridge = weighted(4, &[(0, 1, 1), (1, 2, 0), (2, 3, 1)]);
    let triangle = weighted(3, &[(0, 1, 0), (1, 2, 0), (0, 2, 0)]);
    let looped = weighted(2, &[(0, 1, 0), (0, 0, 7), (1, 1, 7)]);
    for s in [&bridge, &triangle, &looped] {
        for normalized in [false, true] {
            assert!(matches!(
                fiedler_vector(s, true, normalized),
                Err(Error::NotConnected(_))
            ));
            assert_eq!(algebraic_connectivity(s, true, normalized).unwrap(), 0.0);
            // Without weights every edge connects.
            let x = coordinates(&fiedler_vector(s, false, normalized).unwrap());
            assert!((x.iter().map(|x| x * x).sum::<f64>() - 1.0).abs() < 1e-14);
            assert!(algebraic_connectivity(s, false, normalized).unwrap() > 0.0);
        }
    }
    // The order and the spectrum are those of the graph without these edges.
    let mut rng = Rng::new(455);
    for round in 0..60 {
        let n = 3 + round % 6;
        let edges = mixed_edges(&mut rng, n);
        let positive: Vec<_> = edges.iter().copied().filter(|e| e.2 > 0).collect();
        let (s, without) = (weighted(n, &edges), weighted(n, &positive));
        for normalized in [false, true] {
            assert_eq!(
                spectral_ordering(&s, true, normalized).unwrap(),
                spectral_ordering(&without, true, normalized).unwrap()
            );
            assert_eq!(
                laplacian_spectrum(&s, true, normalized).unwrap(),
                laplacian_spectrum(&without, true, normalized).unwrap()
            );
        }
        let vector = fiedler_vector(&s, true, false);
        assert_eq!(vector.is_ok(), parts(n, &edges).len() == 1, "{edges:?}");
    }
}

/// Nodes 3 and 4 have the same neighbors, so `(2 - lambda) (x_3 - x_4) = 0` and they tie. Their
/// computed coordinates differed in the last bit, in one direction on Windows and in the other
/// in WebAssembly.
#[test]
fn mathematical_ties_keep_the_id_order_under_every_labeling() {
    let edges = [(0, 1), (1, 3), (1, 4), (2, 3), (2, 4)];
    let x = [0.811, 0.138, -0.438, -0.256, -0.256];
    for at in permutations(5) {
        let s = weighted(5, &edges.map(|(u, v)| (at[u], at[v], 1)));
        let first = at.iter().position(|&v| v == 0).unwrap();
        let sign = f64::signum(x[first]);
        let mut order: Vec<usize> = (0..5).collect();
        order.sort_by(|&a, &b| {
            f64::total_cmp(&(sign * x[b]), &(sign * x[a])).then(at[a].cmp(&at[b]))
        });
        let want: Vec<String> = order.into_iter().map(|v| format!("v{}", at[v])).collect();
        let got = spectral_ordering(&s, false, false).unwrap();
        assert_eq!(got.iter().map(|v| &**v).collect::<Vec<_>>(), want);
    }
}

/// Copies of a node have the same coordinate, unless the eigenvector lives on the copies alone.
#[test]
fn symmetric_nodes_are_tied_in_larger_graphs() {
    let mut rng = Rng::new(415);
    let mut tied = 0;
    for round in 0..150 {
        // Every node of a random connected graph gets one or two copies with the same
        // neighbors and weights, under random labels.
        let n = 3 + round % 6;
        let mut edges: Vec<(usize, usize, u64)> = (1..n)
            .map(|v| {
                (
                    rng.below(v as u64) as usize,
                    v,
                    1 + rng.below(1 << (round % 40)),
                )
            })
            .collect();
        for u in 0..n {
            for v in u + 1..n {
                if rng.below(3) == 0 && !edges.iter().any(|e| (e.0, e.1) == (u, v)) {
                    edges.push((u, v, 1 + rng.below(1 << (round % 40))));
                }
            }
        }
        let copies: Vec<usize> = (0..n)
            .flat_map(|v| vec![v; 1 + rng.below(3) as usize])
            .collect();
        let mut label: Vec<usize> = (0..copies.len()).collect();
        rng.shuffle(&mut label);
        let mut blown = Vec::new();
        for (i, &a) in copies.iter().enumerate() {
            for (j, &b) in copies.iter().enumerate() {
                if let Some(e) = edges.iter().find(|e| (e.0, e.1) == (a, b)) {
                    blown.push((label[i], label[j], e.2));
                }
            }
        }
        let s = weighted(copies.len(), &blown);
        let x = coordinates(&fiedler_vector(&s, true, round % 2 == 0).unwrap());
        let order = spectral_ordering(&s, true, round % 2 == 0).unwrap();
        let place = |id: &str| order.iter().position(|v| **v == *id).unwrap();
        for i in 0..copies.len() {
            for j in 0..copies.len() {
                let (a, b) = (format!("v{}", label[i]), format!("v{}", label[j]));
                let apart = (x[label[i]] - x[label[j]]).abs();
                if copies[i] == copies[j] && a < b && apart < 1e-6 {
                    tied += 1;
                    assert!(place(&a) < place(&b), "{blown:?}: {order:?} {x:?}");
                }
            }
        }
    }
    assert!(tied > 300, "{tied}");
}

/// A repeated eigenvalue has a plane or a larger space of eigenvectors, whose basis depended on
/// the last bits. The vector is the projection of the first node now, which has a closed form.
#[test]
fn repeated_eigenvalues_have_one_fiedler_vector() {
    let mut rng = Rng::new(4150);
    // A name, the edges, and the coordinate of node j if node i comes first.
    type Family = (usize, Vec<(usize, usize)>, Box<dyn Fn(usize, usize) -> f64>);
    let families: Vec<Family> = vec![
        // Complete: any vector with the sum 0.
        (
            9,
            (0..9).flat_map(|v| (0..v).map(move |u| (u, v))).collect(),
            Box::new(|i, j| if i == j { 8.0 } else { -1.0 }),
        ),
        // Cycle: one wave around it.
        (
            11,
            (0..11).map(|v| (v, (v + 1) % 11)).collect(),
            Box::new(|i, j| (std::f64::consts::TAU * (i as f64 - j as f64) / 11.0).cos()),
        ),
        // Hypercube: the number of equal minus that of different bits.
        (
            16,
            (0..16)
                .flat_map(|v| (0..4).map(move |k| (v, v ^ (1 << k))))
                .filter(|&(u, v)| u < v)
                .collect(),
            Box::new(|i, j| 4.0 - 2.0 * (i ^ j).count_ones() as f64),
        ),
    ];
    for (n, edges, coordinate) in &families {
        for _ in 0..5 {
            let mut at: Vec<usize> = (0..*n).collect();
            rng.shuffle(&mut at);
            let edges: Vec<_> = edges.iter().map(|&(u, v)| (at[u], at[v], 3)).collect();
            let s = weighted(*n, &edges);
            // Labels sort as text: v0 is the first node.
            let first = at.iter().position(|&v| v == 0).unwrap();
            let raw: Vec<f64> = (0..*n).map(|j| coordinate(first, j)).collect();
            let length = raw.iter().map(|x| x * x).sum::<f64>().sqrt();
            for normalized in [false, true] {
                let x = coordinates(&fiedler_vector(&s, true, normalized).unwrap());
                for j in 0..*n {
                    assert!((x[at[j]] - raw[j] / length).abs() < 1e-12, "{n}: {x:?}");
                }
            }
            let mut order: Vec<usize> = (0..*n).collect();
            order.sort_by(|&a, &b| {
                let (x, y) = ((raw[a] * 1e6).round(), (raw[b] * 1e6).round());
                y.total_cmp(&x)
                    .then(format!("v{}", at[a]).cmp(&format!("v{}", at[b])))
            });
            let want: Vec<Arc<str>> = order
                .iter()
                .map(|&j| format!("v{}", at[j]).into())
                .collect();
            assert_eq!(spectral_ordering(&s, true, false).unwrap(), want);
        }
    }
    // The star's center has no projection: the first leaf comes first.
    let star = weighted(6, &[(0, 1, 1), (0, 2, 1), (0, 3, 1), (0, 4, 1), (0, 5, 1)]);
    let order = spectral_ordering(&star, false, false).unwrap();
    assert_eq!(
        order.iter().map(|v| &**v).collect::<String>(),
        "v1v0v2v3v4v5"
    );
}

/// Two states that change with probability `1 / (w + 1)`: the walk waits `w + 1` steps on
/// average, and half of the targets are the start. The eigenvalue `1 - 2 / (w + 1)` rounds to
/// 1 beyond `w = 2^53`, which once made the constant infinite.
#[test]
fn kemeny_constant_of_sticky_walks_is_finite() {
    for k in 0..64 {
        let w = 1u64 << k;
        let s = weighted(2, &[(0, 0, w), (1, 1, w), (0, 1, 1)]);
        let want = (w as f64 + 1.0) / 2.0;
        assert_close(kemeny_constant(&s, true).unwrap(), want, 1e-15);
        // Two heavy pairs joined by a unit edge: by symmetry four hitting times.
        let s = weighted(4, &[(0, 1, w), (1, 2, 1), (2, 3, w)]);
        let edges = [(0, 1, w), (1, 2, 1), (2, 3, w)];
        assert_close(
            kemeny_constant(&s, true).unwrap(),
            exact_kemeny(4, &edges),
            1e-14,
        );
    }
}

/// Kemeny's constant from the hitting-time equations `h_i = 1 + sum_k p_ik h_k`, solved for every
/// target in exact arithmetic. The start does not matter, which is checked as well.
fn exact_kemeny(n: usize, edges: &[(usize, usize, u64)]) -> f64 {
    let mut a = vec![vec![Rational::zero(); n]; n];
    for &(u, v, w) in edges {
        a[u][v] = Rational::from(w);
        a[v][u] = Rational::from(w);
    }
    let degree: Vec<Rational> = a
        .iter()
        .map(|row| row.iter().fold(Rational::zero(), |sum, x| &sum + x))
        .collect();
    let total = degree.iter().fold(Rational::zero(), |sum, x| &sum + x);
    let mut from = vec![Rational::zero(); n];
    for target in 0..n {
        // d_i h_i - sum_k a_ik h_k = d_i over the other nodes, with the right side as column n.
        let mut m: Vec<Vec<Rational>> = (0..n)
            .map(|i| {
                let mut row: Vec<Rational> = a[i].iter().map(|x| -x).collect();
                row[i] = &row[i] + &degree[i];
                row.push(degree[i].clone());
                row
            })
            .collect();
        let others: Vec<usize> = (0..n).filter(|&i| i != target).collect();
        for &p in &others {
            for &i in &others {
                if i != p {
                    let factor = &m[i][p] / &m[p][p];
                    for j in 0..=n {
                        m[i][j] = &m[i][j] - &(&factor * &m[p][j]);
                    }
                }
            }
        }
        let share = &degree[target] / &total;
        for &i in &others {
            from[i] = &from[i] + &(&share * &(&m[i][n] / &m[i][i]));
        }
    }
    assert!(from.iter().all(|x| *x == from[0]), "{from:?}");
    from[0].to_f64()
}

#[test]
fn kemeny_constant_solves_the_hitting_time_equations_at_any_scale() {
    let mut rng = Rng::new(285);
    let mut solved = 0;
    for round in 0..120 {
        let n = 2 + round % 4;
        let edges = mixed_edges(&mut rng, n);
        let got = kemeny_constant(&weighted(n, &edges), true);
        if parts(n, &edges).len() > 1 {
            assert!(matches!(got, Err(Error::NotConnected(_))));
            continue;
        }
        solved += 1;
        assert_close(got.unwrap(), exact_kemeny(n, &edges), 1e-13);
    }
    assert!(solved > 40, "{solved}");
}

/// The coordinates of a disconnected graph are the components: 0 is a repeated eigenvalue.
#[test]
fn spectral_layout_separates_components() {
    // Components {v0, v3}, {v1, v2, v4} and, by an edge without weight, {v5}.
    let edges = [(0, 3, 2), (1, 2, 5), (2, 4, 1), (4, 5, 0)];
    let s = weighted(6, &edges);
    let layout = spectral_layout(&s, true, 1.0, (0.0, 0.0)).unwrap();
    let at: Vec<(f64, f64)> = (0..6).map(|i| layout[format!("v{i}").as_str()]).collect();
    // (1/2, -1/3) / sqrt(1/2 + 1/3) and (1/5, -1) / sqrt(1/5 + 1), rescaled together.
    let (x, y) = ((5f64 / 6.0).sqrt(), (6f64 / 5.0).sqrt());
    let raw = |i: usize| match i {
        0 | 3 => (1.0 / 2.0 / x, 1.0 / 5.0 / y),
        5 => (0.0, -1.0 / y),
        _ => (-1.0 / 3.0 / x, 1.0 / 5.0 / y),
    };
    for (i, got) in at.iter().enumerate() {
        let want = (raw(i).0 * y, raw(i).1 * y);
        assert!(
            (got.0 - want.0).abs() < 1e-14 && (got.1 - want.1).abs() < 1e-14,
            "v{i}: {got:?} {want:?}"
        );
    }
    // With two components the second coordinate is the first eigenvector above 0: here the
    // path's, whose eigenvalue 1 is below the edge's 2.
    let s = weighted(5, &[(0, 3, 1), (1, 2, 1), (2, 4, 1)]);
    let layout = spectral_layout(&s, true, 1.0, (0.0, 0.0)).unwrap();
    let y: Vec<f64> = (0..5).map(|i| layout[format!("v{i}").as_str()].1).collect();
    assert!(
        (y[1] - 1.0).abs() < 1e-14 && (y[4] + 1.0).abs() < 1e-14,
        "{y:?}"
    );
    assert!([0, 2, 3].iter().all(|&i| y[i].abs() < 1e-14), "{y:?}");
}

/// The diagonal of `exp(A)` and its sum, against the plain Taylor series, whose terms are
/// nonnegative.
#[test]
fn subgraph_centrality_is_the_diagonal_of_the_exponential() {
    let mut rng = Rng::new(453);
    for round in 0..12 {
        let n = 1 + round * 2;
        let mut edges = Vec::new();
        let mut a = vec![vec![0.0; n]; n];
        for u in 0..n {
            for v in u..n {
                if rng.below(n as u64) < 3 {
                    edges.push((u, v, 9));
                    (a[u][v], a[v][u]) = (1.0, 1.0);
                }
            }
        }
        let s = weighted(n, &edges);
        let want = taylor_exp(&a);
        let got = coordinates(&subgraph_centrality(&s).unwrap());
        for i in 0..n {
            assert_close(got[i], want[i][i], 1e-12);
        }
        let trace: f64 = (0..n).map(|i| want[i][i]).sum();
        assert_close(estrada_index(&s).unwrap(), trace, 1e-12);
    }
}

/// A dense matrix for 300,000 nodes takes 720 GB, and results for all of their pairs more. An
/// allocation that fails ends the process, so these functions ask before they start. Where the system
/// promises any amount of memory, as macOS does, there is nothing to test, and to try would fill it.
#[test]
fn matrices_beyond_memory_are_size_errors() {
    let refused = Vec::<u8>::new().try_reserve_exact(300_000 * 300_000 * 4);
    if refused.is_ok() {
        eprintln!("not tested: the system promises 360 GB of memory");
        return;
    }
    type Call = fn(&Snapshot) -> Result<(), Error>;
    const AT: (f64, f64) = (0.0, 0.0);
    let calls: [(&str, Call); 27] = [
        ("distances", |s| floyd_warshall(s, true).map(drop)),
        ("adjacency", |s| adjacency_spectrum(s, false).map(drop)),
        ("Laplacian", |s| {
            laplacian_spectrum(s, false, false).map(drop)
        }),
        ("Fiedler", |s| fiedler_vector(s, false, true).map(drop)),
        ("ordering", |s| spectral_ordering(s, false, true).map(drop)),
        ("subgraphs", |s| subgraph_centrality(s).map(drop)),
        ("Estrada", |s| estrada_index(s).map(drop)),
        ("communicability", |s| communicability(s).map(drop)),
        ("betweenness", |s| {
            communicability_betweenness_centrality(s).map(drop)
        }),
        ("resistance", |s| {
            resistance_distance(s, "0", "1", true).map(drop)
        }),
        ("resistances", |s| {
            effective_graph_resistance(s, true).map(drop)
        }),
        ("Kemeny", |s| kemeny_constant(s, true).map(drop)),
        ("trees", |s| {
            number_of_spanning_trees(s, None, true).map(drop)
        }),
        ("similarity", |s| {
            simrank_similarity(s, 0.9, 5, 1e-4, true).map(drop)
        }),
        ("springs", |s| {
            spring_layout(s, None, 5, 1e-4, true, 1.0, AT, 0).map(drop)
        }),
        ("stress", |s| {
            kamada_kawai_layout(s, 5, true, 1.0, AT).map(drop)
        }),
        ("eigenvectors", |s| {
            spectral_layout(s, true, 1.0, AT).map(drop)
        }),
        ("tour", |s| {
            traveling_salesman_problem(s, None, true, TspMethod::Greedy, true, 0).map(drop)
        }),
        ("independent set", |s| maximum_independent_set(s).map(drop)),
        ("all distances", |s| {
            all_pairs_shortest_path_length(s, true, None).map(drop)
        }),
        ("all paths", |s| {
            all_pairs_shortest_path(s, true, None).map(drop)
        }),
        ("all costs", |s| {
            all_pairs_dijkstra_path_length(s, "cost", None).map(drop)
        }),
        ("all costs of any sign", |s| {
            all_pairs_bellman_ford_path_length(s, "cost").map(drop)
        }),
        ("Johnson", |s| johnson(s, "cost").map(drop)),
        ("pairs", |s| non_edges(s).map(drop)),
        ("scores", |s| adamic_adar_index(s, None).map(drop)),
        ("central scores", |s| {
            common_neighbor_centrality(s, None, 0.5).map(drop)
        }),
    ];
    let path = path_graph(300_000, false).unwrap();
    // Should an allocation be granted after all, this does not run for days.
    let limited = |call: &dyn Fn() -> Result<(), Error>| -> Result<(), Error> {
        let token = CancelToken::with_timeout(std::time::Duration::from_secs(60));
        cancel::run(&token, call)?
    };
    for (name, call) in calls {
        let error = limited(&|| call(&path)).unwrap_err();
        assert!(matches!(error, Error::LimitExceeded(_)), "{name}: {error}");
    }
    // A class for every node.
    let nodes = path.nodes();
    let labels: Vec<(&str, &str)> = nodes.iter().map(|id| (&**id, &**id)).collect();
    let classes: [&dyn Fn() -> Result<(), Error>; 2] = [
        &|| harmonic_function(&path, &labels, 1, true).map(drop),
        &|| local_and_global_consistency(&path, &labels, 0.5, 1, true).map(drop),
    ];
    for classify in classes {
        assert!(matches!(limited(classify), Err(Error::LimitExceeded(_))));
    }
    // A graph that is not complete has no such tour, however large it is.
    for tour in [christofides(&path, true), greedy_tsp(&path, None, true)] {
        assert!(matches!(tour, Err(Error::InvalidArgument(_))));
    }
}

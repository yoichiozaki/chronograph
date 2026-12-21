//! Spectral measures of the algorithm library: resistance distances at any weight scale,
//! Laplacians with self-loops.

use chronograph_core::algorithms::{
    algebraic_connectivity, communicability, communicability_betweenness_centrality,
    effective_graph_resistance, fiedler_vector, kemeny_constant, laplacian_spectrum,
    resistance_distance, spectral_ordering,
};
use chronograph_core::{Graph, Snapshot};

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

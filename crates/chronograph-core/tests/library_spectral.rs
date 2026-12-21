//! Spectral measures of the algorithm library: resistance distances at any weight scale.

use chronograph_core::algorithms::{effective_graph_resistance, resistance_distance};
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

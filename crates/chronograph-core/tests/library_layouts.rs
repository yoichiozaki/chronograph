//! Layouts of the algorithm library: force inputs, degenerate parameters and shell selection.

use chronograph_core::algorithms::generators::{empty_graph, path_graph};
use chronograph_core::algorithms::{
    Point, random_layout, shell_layout, spiral_layout, spring_layout,
};
use chronograph_core::{Error, Graph, Snapshot};

fn graph(directed: bool, edges: &[(&str, &str, u64)]) -> Snapshot {
    let mut g = Graph::new(directed);
    for &(u, v, w) in edges {
        for id in [u, v] {
            if !g.has_node(id) {
                g.add_node(id).unwrap();
            }
        }
        g.add_edge(u, v, w).unwrap();
    }
    g.commit("input")
}

/// One Fruchterman–Reingold step from `start` (node order), with `adj[i][j]` the weight of the
/// arc `i -> j` (NetworkX's adjacency matrix rows), then NetworkX's `rescale_layout`.
fn one_step(start: &[Point], adj: &[Vec<f64>], k: f64) -> Vec<Point> {
    let n = start.len();
    let (xs, ys): (Vec<f64>, Vec<f64>) = start.iter().copied().unzip();
    let span = |v: &[f64]| {
        v.iter().copied().fold(f64::MIN, f64::max) - v.iter().copied().fold(f64::MAX, f64::min)
    };
    let t = span(&xs).max(span(&ys)) * 0.1;
    let mut pos = start.to_vec();
    for i in 0..n {
        let (mut fx, mut fy) = (0.0, 0.0);
        for j in 0..n {
            if i != j {
                let (dx, dy) = (start[i].0 - start[j].0, start[i].1 - start[j].1);
                let d = (dx * dx + dy * dy).sqrt().max(0.01);
                let f = k * k / (d * d) - adj[i][j] * d / k;
                fx += dx * f;
                fy += dy * f;
            }
        }
        let len = (fx * fx + fy * fy).sqrt();
        let len = if len < 0.01 { 0.1 } else { len };
        pos[i] = (start[i].0 + fx * t / len, start[i].1 + fy * t / len);
    }
    let (mx, my) = pos.iter().fold((0.0, 0.0), |(a, b), p| (a + p.0, b + p.1));
    let (mx, my) = (mx / n as f64, my / n as f64);
    let lim = pos
        .iter()
        .map(|p| (p.0 - mx).abs().max((p.1 - my).abs()))
        .fold(0.0, f64::max);
    pos.iter()
        .map(|p| ((p.0 - mx) / lim, (p.1 - my) / lim))
        .collect()
}

/// Two opposite arcs once shared one strength, the later one in ID order overwriting the other
/// in both directions.
#[test]
fn spring_layout_pulls_each_node_along_its_own_arcs() {
    let mut layouts = Vec::new();
    for (x, y) in [(1, 1), (100, 1), (1, 100)] {
        let s = graph(true, &[("a", "b", x), ("b", "a", y), ("b", "c", 1)]);
        let start: Vec<Point> = random_layout(&s, (0.0, 0.0), 0)
            .unwrap()
            .into_values()
            .collect();
        let adj = vec![
            vec![0.0, x as f64, 0.0],
            vec![y as f64, 0.0, 1.0],
            vec![0.0, 0.0, 0.0],
        ];
        let want = one_step(&start, &adj, (1.0f64 / 3.0).sqrt());
        let got: Vec<Point> = spring_layout(&s, None, 1, 1e-4, true, 1.0, (0.0, 0.0), 0)
            .unwrap()
            .into_values()
            .collect();
        for (p, q) in got.iter().zip(&want) {
            assert!(
                (p.0 - q.0).abs() < 1e-12 && (p.1 - q.1).abs() < 1e-12,
                "{got:?} != {want:?}"
            );
        }
        layouts.push(got);
    }
    assert_ne!(layouts[0], layouts[1]);
    assert_ne!(layouts[0], layouts[2]);
    assert_ne!(layouts[1], layouts[2]);
    // An undirected edge pulls both of its ends.
    let s = graph(false, &[("a", "b", 5), ("b", "c", 1)]);
    let start: Vec<Point> = random_layout(&s, (0.0, 0.0), 3)
        .unwrap()
        .into_values()
        .collect();
    let adj = vec![
        vec![0.0, 5.0, 0.0],
        vec![5.0, 0.0, 1.0],
        vec![0.0, 1.0, 0.0],
    ];
    let want = one_step(&start, &adj, (1.0f64 / 3.0).sqrt());
    let got: Vec<Point> = spring_layout(&s, None, 1, 1e-4, true, 1.0, (0.0, 0.0), 3)
        .unwrap()
        .into_values()
        .collect();
    for (p, q) in got.iter().zip(&want) {
        assert!((p.0 - q.0).abs() < 1e-12 && (p.1 - q.1).abs() < 1e-12);
    }
}

fn finite(layout: &std::collections::BTreeMap<std::sync::Arc<str>, Point>) -> bool {
    layout.values().all(|p| p.0.is_finite() && p.1.is_finite())
}

/// Forces of `k = 1e200` or `1e-310` overflow and once gave only NaN coordinates; `k = 0` was
/// accepted on graphs of at most one node.
#[test]
fn spring_layout_rejects_k_without_finite_forces() {
    let path = graph(false, &[("a", "b", 1)]);
    for k in [1e200, 1e-310, 1e-320] {
        let result = spring_layout(&path, Some(k), 50, 1e-4, false, 1.0, (0.0, 0.0), 0);
        assert!(
            matches!(result, Err(Error::InvalidArgument(_))),
            "{k}: {result:?}"
        );
    }
    for n in 0..3 {
        let s = empty_graph(n, false).unwrap();
        for k in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let result = spring_layout(&s, Some(k), 50, 1e-4, false, 1.0, (0.0, 0.0), 0);
            assert!(matches!(result, Err(Error::InvalidArgument(_))), "{n} {k}");
        }
        let layout = spring_layout(&s, Some(0.5), 50, 1e-4, false, 1.0, (0.0, 0.0), 0).unwrap();
        assert_eq!(layout.len(), n);
        assert!(finite(&layout));
    }
    // Large but representable forces still give a layout.
    for k in [1e100, 1e-100, 0.3] {
        let layout = spring_layout(&path, Some(k), 50, 1e-4, false, 1.0, (0.0, 0.0), 0).unwrap();
        assert!(finite(&layout), "{k}: {layout:?}");
    }
}

/// A zero (or nearly zero) resolution divided by zero in the equidistant spiral and returned
/// only NaN coordinates.
#[test]
fn spiral_layout_rejects_resolutions_without_finite_positions() {
    let s = path_graph(3, false).unwrap();
    let invalid = |r: f64, equidistant: bool| {
        matches!(
            spiral_layout(&s, 1.0, (0.0, 0.0), r, equidistant),
            Err(Error::InvalidArgument(_))
        )
    };
    for r in [0.0, -0.0, 1e-320, -1e-320] {
        assert!(invalid(r, true), "{r}");
    }
    for r in [f64::NAN, f64::INFINITY] {
        assert!(invalid(r, true) && invalid(r, false), "{r}");
    }
    for n in [0, 1] {
        let tiny = empty_graph(n, false).unwrap();
        assert!(spiral_layout(&tiny, 1.0, (0.0, 0.0), 0.0, true).is_err());
    }
    for (r, equidistant) in [
        (0.35, true),
        (-2.0, true),
        (1e-100, true),
        (0.0, false),
        (0.35, false),
    ] {
        let layout = spiral_layout(&s, 1.0, (0.0, 0.0), r, equidistant).unwrap();
        assert!(finite(&layout), "{r} {equidistant}: {layout:?}");
    }
}

/// Graphs of at most one node once returned before resolving the shells: unknown IDs passed
/// and an unlisted singleton was placed.
#[test]
fn shell_layout_resolves_shells_on_tiny_graphs() {
    for n in 0..3 {
        let s = empty_graph(n, false).unwrap();
        let missing: &[Vec<&str>] = &[vec!["missing"]];
        assert_eq!(
            shell_layout(&s, Some(missing), 1.0, (0.0, 0.0), None).unwrap_err(),
            Error::NodeNotFound("missing".into())
        );
        assert!(
            shell_layout(&s, Some(&[]), 1.0, (0.0, 0.0), None)
                .unwrap()
                .is_empty()
        );
        let empty_shell: &[Vec<&str>] = &[vec![]];
        assert!(
            shell_layout(&s, Some(empty_shell), 1.0, (0.0, 0.0), None)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            shell_layout(&s, None, 1.0, (0.0, 0.0), None).unwrap().len(),
            n
        );
    }
    let one = empty_graph(1, false).unwrap();
    let listed: &[Vec<&str>] = &[vec!["0"]];
    let layout = shell_layout(&one, Some(listed), 1.0, (2.0, 3.0), None).unwrap();
    assert_eq!(
        layout.into_iter().collect::<Vec<_>>(),
        [("0".into(), (2.0, 3.0))]
    );
}

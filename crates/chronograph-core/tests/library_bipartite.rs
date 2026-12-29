//! Bipartite algorithms of the algorithm library: validated sides and matchings.

use std::sync::Arc;

use chronograph_core::algorithms::{
    bipartite_density, bipartite_sets, bipartite_vertex_cover, hopcroft_karp_matching,
};
use chronograph_core::{Error, Graph, Snapshot};

fn graph(directed: bool, nodes: &[&str], edges: &[(&str, &str)]) -> Snapshot {
    let mut g = Graph::new(directed);
    g.add_nodes(nodes.iter().copied()).unwrap();
    g.add_edges(edges.iter().map(|&(u, v)| (u, v, 1))).unwrap();
    g.commit("input")
}

fn invalid<T: std::fmt::Debug>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::InvalidArgument(_)))
}

/// A matching that is not maximum, contains a non-edge or reuses an endpoint once gave a
/// cover twice as large as necessary on a three-node star.
#[test]
fn vertex_covers_need_a_valid_maximum_matching() {
    let star = graph(false, &["a", "b", "c"], &[("a", "b"), ("a", "c")]);
    let top: &[&str] = &["a"];
    for matching in [vec![], vec![("b", "c")], vec![("a", "b"), ("a", "c")]] {
        let result = bipartite_vertex_cover(&star, &matching, Some(top));
        assert!(invalid(result), "{matching:?}");
    }
    let cover = bipartite_vertex_cover(&star, &[("a", "b")], Some(top)).unwrap();
    assert_eq!(cover, [Arc::from("a")]);
    assert!(invalid(bipartite_vertex_cover(&star, &[("c", "b")], None)));
    // Hopcroft-Karp matchings give covers of their size on random bipartite graphs.
    let mut state = 11u64;
    let mut next = move |k: u64| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) % k
    };
    for _ in 0..30 {
        let left: Vec<String> = (0..6).map(|i| format!("l{i}")).collect();
        let right: Vec<String> = (0..5).map(|i| format!("r{i}")).collect();
        let mut g = Graph::undirected();
        g.add_nodes(left.iter().chain(&right).map(String::as_str))
            .unwrap();
        for l in &left {
            for r in &right {
                if next(3) == 0 {
                    g.add_edge(l, r, 1).unwrap();
                }
            }
        }
        let s = g.commit("random");
        let top: Vec<&str> = left.iter().map(String::as_str).collect();
        let matching = hopcroft_karp_matching(&s, Some(&top)).unwrap();
        let pairs: Vec<(&str, &str)> = matching.iter().map(|(u, v)| (&**u, &**v)).collect();
        let cover = bipartite_vertex_cover(&s, &pairs, Some(&top)).unwrap();
        assert_eq!(cover.len(), matching.len());
        for (u, v, _) in s.edges() {
            assert!(cover.contains(&u) || cover.contains(&v));
        }
        if let Some((u, v)) = pairs.first() {
            // Dropping a pair of a maximum matching leaves an augmenting path.
            assert!(
                invalid(bipartite_vertex_cover(&s, &pairs[1..], Some(&top))),
                "{u} {v}"
            );
        }
    }
}

/// Sides that are not one side of a bipartition once divided by zero (empty or full sides) or
/// gave plausible densities (a side containing a whole edge).
#[test]
fn bipartite_density_needs_one_side_of_a_bipartition() {
    for directed in [false, true] {
        let s = graph(directed, &["a", "b", "c"], &[("a", "b"), ("a", "c")]);
        for side in [&[][..], &["a", "b"], &["a", "b", "c"], &["b"]] {
            assert!(invalid(bipartite_density(&s, side)), "{side:?}");
        }
        let want = if directed { 0.5 } else { 1.0 };
        assert_eq!(bipartite_density(&s, &["a"]).unwrap(), want);
        assert_eq!(bipartite_density(&s, &["b", "c", "b"]).unwrap(), want);
        assert_eq!(
            bipartite_density(&s, &["missing"]).unwrap_err(),
            Error::NodeNotFound("missing".into())
        );
    }
    let edgeless = graph(false, &["a", "b", "c"], &[]);
    for side in [&[][..], &["a"], &["a", "b", "c"]] {
        assert_eq!(bipartite_density(&edgeless, side).unwrap(), 0.0);
    }
}

/// The matching once had `b` on top of `b -> a`, unlike the sides of the same graph.
#[test]
fn the_smallest_node_of_each_component_is_on_top() {
    let one = graph(true, &["a", "b"], &[("b", "a")]);
    let (top, bottom) = bipartite_sets(&one, None).unwrap();
    assert_eq!((&*top[0], &*bottom[0]), ("a", "b"));
    let two = graph(true, &["a", "b", "c", "d"], &[("b", "a"), ("d", "c")]);
    assert!(invalid(bipartite_sets(&two, None)));
    for (s, top) in [(&one, &["a"][..]), (&two, &["a", "c"])] {
        let matching = hopcroft_karp_matching(s, None).unwrap();
        assert_eq!(matching, hopcroft_karp_matching(s, Some(top)).unwrap());
        let pairs: Vec<(&str, &str)> = matching.iter().map(|(u, v)| (&**u, &**v)).collect();
        assert_eq!(pairs, [("a", "b"), ("c", "d")][..top.len()]);
        let cover = bipartite_vertex_cover(s, &pairs, None).unwrap();
        assert_eq!(cover, bipartite_vertex_cover(s, &pairs, Some(top)).unwrap());
    }
}

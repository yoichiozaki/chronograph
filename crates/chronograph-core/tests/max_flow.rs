//! Maximum flows and minimal minimum cuts maintained across versions, checked against an
//! Edmonds–Karp oracle on the map model.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use chronograph_core::{Error, Graph, MaxFlow, Snapshot, UpdateMode, UpdatePolicy, max_flow};
use common::{Model, Rng};

fn check(m: &Model, index: &MaxFlow, s: &str, t: &str, ctx: &str) {
    let (value, side) = m.max_flow(s, t);
    assert_eq!(index.value(), value, "{ctx}: value");
    let got: Vec<String> = index.source_side().iter().map(|x| x.to_string()).collect();
    assert_eq!(got, side, "{ctx}: cut");
    let cut: u128 = index.cut_edges().iter().map(|e| e.2 as u128).sum();
    assert_eq!(cut, value, "{ctx}: cut capacity");
    for n in &m.nodes {
        assert_eq!(index.on_source_side(n).unwrap(), side.contains(n), "{ctx}");
    }
    check_flow(m, &index.flow(), value, (s, t), ctx);
}

/// `flow` is a flow of this value on the model: sorted, one entry for each pair, within the
/// capacities and conserved at every node but the terminals.
fn check_flow(
    m: &Model,
    flow: &[(Arc<str>, Arc<str>, u64)],
    value: u128,
    (s, t): (&str, &str),
    ctx: &str,
) {
    assert!(flow.is_sorted(), "{ctx}: {flow:?}");
    let mut pairs = BTreeSet::new();
    let mut net: BTreeMap<&str, i128> = BTreeMap::new();
    for (u, v, amount) in flow {
        assert!(u != v && *amount > 0, "{ctx}: {flow:?}");
        assert!(pairs.insert((u.min(v), u.max(v))), "{ctx}: {flow:?}");
        let capacity = m.edges.get(&m.key(u, v)).copied().unwrap_or(0);
        assert!(*amount <= capacity, "{ctx}: {u} -> {v}: {amount}");
        *net.entry(u).or_default() += i128::from(*amount);
        *net.entry(v).or_default() -= i128::from(*amount);
    }
    net.retain(|_, amount| *amount != 0);
    let value = value as i128;
    let expected = [(s, value), (t, -value)].into_iter().filter(|e| e.1 != 0);
    assert_eq!(net, expected.collect(), "{ctx}: {flow:?}");
}

#[test]
fn classic_network_and_wide_capacities() {
    // CLRS figure 26.1: maximum flow 23.
    let mut g = Graph::directed();
    g.add_nodes(["s", "v1", "v2", "v3", "v4", "t"]).unwrap();
    g.add_edges([
        ("s", "v1", 16),
        ("s", "v2", 13),
        ("v2", "v1", 4),
        ("v1", "v3", 12),
        ("v3", "v2", 9),
        ("v2", "v4", 14),
        ("v4", "v3", 7),
        ("v3", "t", 20),
        ("v4", "t", 4),
    ])
    .unwrap();
    let f = max_flow(&g.commit(""), "s", "t").unwrap();
    assert_eq!(f.value(), 23);
    let side: Vec<String> = f.source_side().iter().map(|x| x.to_string()).collect();
    assert_eq!(side, ["s", "v1", "v2", "v4"]);
    // Two disjoint paths of capacity 2^64 - 1 carry more than u64 can hold.
    let mut w = Graph::undirected();
    w.add_nodes(["s", "a", "b", "t"]).unwrap();
    w.add_edges([
        ("s", "a", u64::MAX),
        ("a", "t", u64::MAX),
        ("s", "b", u64::MAX),
        ("b", "t", u64::MAX),
    ])
    .unwrap();
    let wide = max_flow(&w.commit(""), "t", "s").unwrap();
    assert_eq!(wide.value(), 2 * u64::MAX as u128);
    // The amounts are exact, in the direction of the flow.
    let flow = wide.flow();
    let got: Vec<_> = flow.iter().map(|(u, v, f)| (&**u, &**v, *f)).collect();
    let all = u64::MAX;
    assert_eq!(
        got,
        [
            ("a", "s", all),
            ("b", "s", all),
            ("t", "a", all),
            ("t", "b", all)
        ]
    );
}

#[test]
fn a_moved_index_may_hold_another_maximum_flow() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "m", "a", "b", "t"]).unwrap();
    g.add_edges([("s", "m", 1), ("m", "b", 1), ("b", "t", 1)])
        .unwrap();
    let old = max_flow(&g.commit("through b"), "s", "t").unwrap();
    g.add_edges([("m", "a", 1), ("a", "t", 1)]).unwrap();
    let target = g.commit("a as well");
    let (moved, fresh) = (
        old.at(&target).unwrap(),
        max_flow(&target, "s", "t").unwrap(),
    );
    assert_eq!(moved.flow(), old.flow());
    assert_ne!(moved.flow(), fresh.flow());
    assert_eq!(
        (moved.value(), moved.cut_edges()),
        (fresh.value(), fresh.cut_edges())
    );
}

#[test]
fn insertions_continue_from_the_previous_flow() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b", "t"]).unwrap();
    g.add_edges([("s", "a", 5), ("a", "t", 2), ("s", "b", 1), ("b", "t", 7)])
        .unwrap();
    let v1 = MaxFlow::build(&g.commit(""), "s", "t").unwrap();
    assert_eq!(v1.value(), 3);
    g.add_edge("a", "b", 4).unwrap();
    let v2 = v1.at(&g.commit("bypass")).unwrap();
    // The source's arcs (5 + 1) are now the bottleneck.
    assert_eq!((v2.value(), v2.mode()), (6, UpdateMode::Incremental));
    assert!(v2.stats().augmenting_paths >= 1);
    g.set_weight("s", "a", 2).unwrap();
    let conservative = v2.at(&g.commit("narrower")).unwrap();
    assert_eq!(conservative.mode(), UpdateMode::Rebuild);
    assert!(
        conservative
            .stats()
            .reason
            .as_deref()
            .unwrap()
            .contains("lowered")
    );
    assert_eq!(conservative.value(), 3);
    let dynamic = v2
        .with_policy(UpdatePolicy::Dynamic)
        .at(conservative.snapshot())
        .unwrap();
    assert_eq!(
        (dynamic.value(), dynamic.mode()),
        (3, UpdateMode::Incremental)
    );
    assert_eq!(dynamic.stats().repaired_pairs, 1);
}

fn side(index: &MaxFlow) -> Vec<String> {
    index.source_side().iter().map(|s| s.to_string()).collect()
}

#[test]
fn repairs_that_reroute_many_paths_stay_within_the_budget() {
    // All flow uses x -> y; closing it reroutes k units one path at a time through k parallel
    // unit routes x -> a_i -> y. Every rerouting search expands x's k + 2 arcs, so the repairs
    // exceed the budget and the update rebuilds instead of doing k^2 work.
    let k = 2_000u64;
    let mut g = Graph::directed();
    g.add_nodes(["s", "p", "x", "y", "t"]).unwrap();
    g.add_edges([("s", "p", k), ("p", "x", k), ("x", "y", k), ("y", "t", k)])
        .unwrap();
    let routes: Vec<String> = (0..k).map(|i| format!("a{i:04}")).collect();
    g.add_nodes(routes.iter().map(String::as_str)).unwrap();
    for a in &routes {
        g.add_edges([("x", a.as_str(), 1), (a.as_str(), "y", 1)])
            .unwrap();
    }
    let index = MaxFlow::build_with(&g.commit(""), "s", "t", UpdatePolicy::Dynamic).unwrap();
    assert_eq!(index.value(), u128::from(k));
    g.set_weight("x", "y", 0).unwrap();
    let target = g.commit("closed");
    let next = index.at(&target).unwrap();
    let s = next.stats();
    assert_eq!(next.mode(), UpdateMode::Rebuild, "{s:?}");
    assert!(s.reason.as_deref().unwrap().contains("repairs"), "{s:?}");
    assert_eq!(next.value(), u128::from(k));
    // The stats count the abandoned repair (one cutback, its searches and rerouting paths) on
    // top of the fresh solve's work.
    let fresh = max_flow(&target, "s", "t").unwrap();
    let f = fresh.stats();
    assert_eq!((s.repaired_pairs, f.repaired_pairs), (1, 0), "{s:?}");
    assert!(s.scanned_edges > f.scanned_edges + 4096, "{s:?} vs {f:?}");
    assert!(s.augmenting_paths > f.augmenting_paths, "{s:?} vs {f:?}");
    assert_eq!(s.phases, f.phases, "{s:?} vs {f:?}");
    assert_eq!(side(&next), side(&fresh));
}

#[test]
fn blocking_flows_count_every_entry_they_test() {
    // A chain s -> p0 -> ... -> p(k-1) of capacity k, then k unit routes p(k-1) -> t_i -> t.
    // Each of the k augmenting paths restarts at the source and re-tests the current arc of
    // every chain node: about k^2 entries, which a count of adjacency reads and level searches
    // (12k + 1 here) misses.
    for k in [10u64, 50, 200] {
        let mut g = Graph::directed();
        let chain: Vec<String> = std::iter::once("s".to_string())
            .chain((0..k).map(|i| format!("p{i:03}")))
            .collect();
        let tails: Vec<String> = (0..k).map(|i| format!("t{i:03}")).collect();
        g.add_nodes(chain.iter().chain(&tails)).unwrap();
        g.add_node("t").unwrap();
        for pair in chain.windows(2) {
            g.add_edge(&pair[0], &pair[1], k).unwrap();
        }
        for tail in &tails {
            g.add_edge(chain.last().unwrap(), tail, 1).unwrap();
            g.add_edge(tail, "t", 1).unwrap();
        }
        let flow = max_flow(&g.commit("shared prefix"), "s", "t").unwrap();
        assert_eq!(
            (flow.value(), side(&flow)),
            (u128::from(k), vec!["s".to_string()])
        );
        let s = flow.stats();
        assert_eq!((s.phases, s.augmenting_paths), (2, k));
        // 6k adjacency entries read, 6k tested by the first level search and 1 by the second,
        // and k^2 + 3k by the blocking flow.
        assert_eq!(s.scanned_edges, k * k + 15 * k + 1, "{s:?}");
    }
}

#[test]
fn a_warm_start_may_take_more_phases_than_a_fresh_solve() {
    // k disjoint unit-capacity matching chains: the old flow matches a_i_j with b_i_{j+1}, the
    // new arcs allow the diagonal a_i_j -> b_i_j. Continuing from the old matching needs one
    // alternating path per chain, all of different lengths, so one Dinic phase each; a fresh
    // solve augments every diagonal path in a single blocking flow.
    let k = 8;
    let (mut old, mut new) = (Vec::new(), Vec::new());
    for i in 0..k {
        for j in 0..=i {
            let (a, b) = (format!("a{i}_{j}"), format!("b{i}_{j}"));
            if j < i {
                old.push(("s".to_string(), a.clone()));
                old.push((a.clone(), format!("b{i}_{}", j + 1)));
            }
            if j > 0 {
                old.push((b.clone(), "t".to_string()));
            }
            new.push((a.clone(), b.clone()));
            if j == 0 {
                new.push((b.clone(), "t".to_string()));
            }
            if j == i {
                new.push(("s".to_string(), a));
            }
        }
    }
    let mut g = Graph::directed();
    let mut nodes: Vec<&String> = old.iter().chain(&new).flat_map(|(u, v)| [u, v]).collect();
    nodes.sort();
    nodes.dedup();
    g.add_nodes(nodes).unwrap();
    for (u, v) in &old {
        g.add_edge(u, v, 1).unwrap();
    }
    let p = g.commit("shifted matching");
    for (u, v) in &new {
        g.add_edge(u, v, 1).unwrap();
    }
    let q = g.commit("diagonal");
    let warm = max_flow(&p, "s", "t").unwrap().at(&q).unwrap();
    let fresh = max_flow(&q, "s", "t").unwrap();
    assert_eq!(warm.mode(), UpdateMode::Incremental);
    assert_eq!((warm.value(), fresh.value()), (36, 36));
    assert_eq!(warm.source_side(), fresh.source_side());
    assert_eq!(warm.cut_edges(), fresh.cut_edges());
    assert_eq!((warm.stats().phases, fresh.stats().phases), (k + 1, 2));
}

#[test]
fn simultaneous_deletions_on_one_path_repair_without_a_rebuild() {
    for directed in [true, false] {
        for reversed in [false, true] {
            // Both arcs of s -> a -> t go in one commit: their cutbacks cancel at a.
            let mut ids = vec!["s", "a", "t"];
            if reversed {
                ids.reverse();
            }
            let mut g = Graph::new(directed);
            g.add_nodes(ids).unwrap();
            g.add_edges([("s", "a", 1), ("a", "t", 1)]).unwrap();
            let base = g.commit("path");
            let index = MaxFlow::build_with(&base, "s", "t", UpdatePolicy::Dynamic).unwrap();
            g.remove_edges([("s", "a"), ("a", "t")]).unwrap();
            let moved = index.at(&g.commit("no path")).unwrap();
            let ctx = format!("directed {directed}, reversed {reversed}");
            assert_eq!(moved.mode(), UpdateMode::Incremental, "{ctx}");
            assert_eq!(moved.stats().reason, None, "{ctx}");
            assert_eq!(moved.stats().repaired_pairs, 2, "{ctx}");
            assert_eq!(
                (moved.value(), side(&moved)),
                (0, vec!["s".to_string()]),
                "{ctx}"
            );
            // A longer path losing two of its arcs, next to a second route through x.
            let mut ids = vec!["s", "a", "b", "c", "x", "t"];
            if reversed {
                ids.reverse();
            }
            let mut g = Graph::new(directed);
            g.add_nodes(ids).unwrap();
            g.add_edges([
                ("s", "a", 2),
                ("a", "b", 2),
                ("b", "c", 2),
                ("c", "t", 2),
                ("s", "x", 1),
                ("x", "t", 1),
            ])
            .unwrap();
            let base = g.commit("two routes");
            let index = MaxFlow::build_with(&base, "s", "t", UpdatePolicy::Dynamic).unwrap();
            assert_eq!(index.value(), 3);
            g.remove_edges([("a", "b"), ("c", "t")]).unwrap();
            let target = g.commit("one route");
            let moved = index.at(&target).unwrap();
            let fresh = max_flow(&target, "s", "t").unwrap();
            assert_eq!(moved.mode(), UpdateMode::Incremental, "{ctx}");
            assert_eq!(moved.stats().reason, None, "{ctx}");
            assert_eq!((moved.value(), side(&moved)), (1, side(&fresh)), "{ctx}");
            assert_eq!(moved.cut_edges(), fresh.cut_edges(), "{ctx}");
        }
    }
}

#[test]
fn update_stats_do_not_depend_on_hash_order() {
    // Two new routes leave the source; which one the cut-reuse search expands first decides
    // whether x1's fifty arcs are scanned before the sink is found. Seeds are sorted, so every
    // run of the same update reports the same work.
    let mut g = Graph::directed();
    g.add_nodes(["s", "t", "x0", "x1", "y0"]).unwrap();
    let fan: Vec<String> = (0..50).map(|i| format!("f{i:02}")).collect();
    g.add_nodes(fan.iter().map(String::as_str)).unwrap();
    let index = MaxFlow::build(&g.commit("no edges"), "s", "t").unwrap();
    g.add_edges([
        ("s", "x0", 1),
        ("x0", "x1", 1),
        ("s", "y0", 1),
        ("y0", "t", 1),
    ])
    .unwrap();
    for f in &fan {
        g.add_edge("x1", f, 1).unwrap();
    }
    let target = g.commit("routes");
    let first = index.at(&target).unwrap();
    assert_eq!(first.value(), 1);
    for _ in 0..16 {
        let again = index.at(&target).unwrap();
        assert_eq!(again.stats(), first.stats());
    }
}

#[test]
fn a_zero_flow_is_solved_from_zero_once_the_sink_is_reachable() {
    // s -> a and b -> t are not connected: the flow is 0 and the source side is {s, a}.
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b", "c", "t"]).unwrap();
    g.add_edges([("s", "a", 2), ("b", "t", 3)]).unwrap();
    let index = MaxFlow::build_with(&g.commit("apart"), "s", "t", UpdatePolicy::Dynamic).unwrap();
    assert_eq!(
        (index.value(), side(&index)),
        (0, vec!["a".into(), "s".into()])
    );
    // a -> c only grows the source side: the cut is reused.
    let mut w = g.commit("").branch();
    w.add_edge("a", "c", 1).unwrap();
    let grown = index.at(&w.commit("spur")).unwrap();
    let s = grown.stats();
    assert!(s.reused_cut && s.mode == UpdateMode::Incremental, "{s:?}");
    assert_eq!(side(&grown), ["a", "c", "s"]);
    // a -> b connects the source to the sink. The search reads b's two lists (out: t, in: a)
    // and tests both entries, then reaches t: nothing of the zero flow can be reused, so the
    // index solves from zero and reports a rebuild with the search's four entries.
    g.add_edge("a", "b", 1).unwrap();
    let target = g.commit("bridge");
    let moved = index.at(&target).unwrap();
    let fresh = max_flow(&target, "s", "t").unwrap();
    let s = moved.stats();
    assert_eq!(moved.mode(), UpdateMode::Rebuild, "{s:?}");
    assert!(
        s.reason.as_deref().unwrap().contains("previous flow was 0"),
        "{s:?}"
    );
    assert!(!s.reused_cut, "{s:?}");
    assert_eq!(s.scanned_edges, 4 + fresh.stats().scanned_edges, "{s:?}");
    assert_eq!((s.phases, s.augmenting_paths), (fresh.stats().phases, 1));
    assert_eq!((moved.value(), side(&moved)), (1, side(&fresh)));
    assert_eq!(moved.cut_edges(), fresh.cut_edges());
    // A nonzero flow still continues from the previous flow.
    g.add_edge("s", "b", 4).unwrap();
    let wider = moved.at(&g.commit("second route")).unwrap();
    assert_eq!((wider.mode(), wider.value()), (UpdateMode::Incremental, 3));
}

#[test]
fn a_zero_flow_bounds_the_search_for_new_paths() {
    // The source side is {s}; a new arc opens a 3,000-node chain that never reaches the sink.
    // Searching it costs four entries per node, over the budget of max(4096, |S| m / (2 n)) =
    // 4096 entries, so the index solves from zero (the same single level search a fresh build
    // runs) instead of finishing the search.
    let names: Vec<String> = (0..3_000).map(|i| format!("c{i:04}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(["s", "t"]).unwrap();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    for pair in names.windows(2) {
        g.add_edge(&pair[0], &pair[1], 1).unwrap();
    }
    let index = MaxFlow::build(&g.commit("chain"), "s", "t").unwrap();
    assert_eq!((index.value(), index.source_side().len()), (0, 1));
    let mut w = g.commit("").branch();
    w.add_edge("s", &names[2_100], 1).unwrap();
    let short = w.commit("tail of the chain");
    let reused = index.at(&short).unwrap();
    assert!(reused.stats().reused_cut, "{:?}", reused.stats());
    assert_eq!(reused.source_side().len(), 901);
    g.add_edge("s", &names[0], 1).unwrap();
    let target = g.commit("whole chain");
    let moved = index.at(&target).unwrap();
    let fresh = max_flow(&target, "s", "t").unwrap();
    let s = moved.stats();
    assert_eq!(moved.mode(), UpdateMode::Rebuild, "{s:?}");
    assert!(s.reason.as_deref().unwrap().contains("budget"), "{s:?}");
    // The search examined 1,024 nodes; the next list no longer fitted and was not read.
    assert_eq!(s.scanned_edges, fresh.stats().scanned_edges + 4_096);
    assert_eq!((moved.value(), side(&moved)), (0, side(&fresh)));
    assert_eq!(side(&fresh).len(), 3_001);
}

#[test]
fn a_list_beyond_the_budget_is_not_read_and_not_counted() {
    // The first node that the search meets is a hub with more neighbors than the budget allows.
    let leaves: Vec<String> = (0..5_000).map(|i| format!("l{i:04}")).collect();
    let mut g = Graph::directed();
    g.add_nodes(["s", "h", "t"]).unwrap();
    g.add_nodes(&leaves).unwrap();
    g.add_edges(leaves.iter().map(|l| ("h", l.as_str(), 1)))
        .unwrap();
    let index = MaxFlow::build(&g.commit("hub apart"), "s", "t").unwrap();
    g.add_edge("s", "h", 1).unwrap();
    let target = g.commit("hub reached");
    let moved = index.at(&target).unwrap();
    let fresh = max_flow(&target, "s", "t").unwrap();
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert!(moved.stats().reason.as_deref().unwrap().contains("budget"));
    assert_eq!(moved.stats().scanned_edges, fresh.stats().scanned_edges);
}

#[test]
fn a_rerouting_search_counts_the_entries_it_tests() {
    // Two units reach the hub h on the way to the sink 0 when b1 and b2 are bypassed: s -> p,
    // p -> xi -> bi -> 0 before, p -> xi -> h -> 0 after. The first search reads the list of h,
    // whose first entry is the sink; the second finds it in the list read before.
    let scanned = |n: usize| {
        let leaves: Vec<String> = (0..n).map(|i| format!("l{i:04}")).collect();
        let mut g = Graph::directed();
        g.add_nodes(["0", "s", "p", "x1", "x2", "b1", "b2", "h"])
            .unwrap();
        g.add_nodes(&leaves).unwrap();
        g.add_edges([("s", "p", 2), ("h", "0", 9)]).unwrap();
        for (x, b) in [("x1", "b1"), ("x2", "b2")] {
            g.add_edges([("p", x, 1), (x, b, 1), (b, "0", 1), (x, "h", 1)])
                .unwrap();
        }
        g.add_edges(leaves.iter().map(|l| ("h", l.as_str(), 1)))
            .unwrap();
        let policy = UpdatePolicy::Dynamic;
        let index = MaxFlow::build_with(&g.commit("direct"), "s", "0", policy).unwrap();
        g.remove_edges([("x1", "b1"), ("x2", "b2")]).unwrap();
        let moved = index.at(&g.commit("through the hub")).unwrap();
        let s = moved.stats().clone();
        assert_eq!((moved.value(), s.mode), (2, UpdateMode::Incremental));
        assert_eq!((s.repaired_pairs, s.augmenting_paths), (2, 4));
        s.scanned_edges
    };
    // h: n + 3 entries read once and one tested by each search. x1 and x2: two read and two
    // tested each; b1 and b2, whose deficits the sink fills: one and one each; s: one and one.
    for n in [1_000, 2_000] {
        assert_eq!(scanned(n), (n as u64 + 3) + 2 + 8 + 4 + 2);
    }
}

#[test]
fn reductions_away_from_the_flow_keep_the_cut() {
    for directed in [true, false] {
        let mut g = Graph::new(directed);
        g.add_nodes(["s", "a", "b", "c", "t", "x", "y"]).unwrap();
        // The arc a -> t is the cut: s, a, b and c are on the source side.
        g.add_edges([
            ("s", "a", 9),
            ("a", "t", 1),
            ("a", "b", 5),
            ("s", "b", 5),
            ("b", "c", 5),
            ("x", "y", 5),
        ])
        .unwrap();
        let policy = UpdatePolicy::Dynamic;
        let index = MaxFlow::build_with(&g.commit("base"), "s", "t", policy).unwrap();
        assert_eq!((index.value(), side(&index).len()), (1, 4));
        let at = |edit: &dyn Fn(&mut Graph)| {
            let mut w = index.snapshot().branch();
            edit(&mut w);
            let target = w.commit("edited");
            let moved = index.at(&target).unwrap();
            let fresh = max_flow(&target, "s", "t").unwrap();
            assert_eq!((moved.value(), side(&moved)), (fresh.value(), side(&fresh)));
            assert_eq!(moved.cut_edges(), fresh.cut_edges());
            assert_eq!(moved.mode(), UpdateMode::Incremental);
            moved.stats().clone()
        };
        // Off the source side, or lowered without closing the arc: nothing is searched.
        let edits: [&dyn Fn(&mut Graph); 3] = [
            &|g| g.remove_node("y").unwrap(),
            &|g| g.remove_edge("x", "y").unwrap(),
            &|g| g.set_weights([("a", "b", 1), ("s", "a", 2)]).unwrap(),
        ];
        for edit in edits {
            let s = at(edit);
            assert!(s.reused_cut && s.scanned_edges == 0, "{s:?}");
        }
        // A closed arc within the source side may cut nodes off: the side is searched again.
        let s = at(&|g| g.remove_edge("b", "c").unwrap());
        assert!(!s.reused_cut && s.phases == 1, "{s:?}");
    }
}

#[test]
fn a_zero_flow_with_reductions_reuses_the_cut_or_solves_from_zero() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b", "c", "t", "x"]).unwrap();
    g.add_edges([("s", "a", 2), ("a", "b", 2), ("s", "b", 2), ("c", "t", 1)])
        .unwrap();
    let policy = UpdatePolicy::Dynamic;
    let index = MaxFlow::build_with(&g.commit("apart"), "s", "t", policy).unwrap();
    let at = |edit: &dyn Fn(&mut Graph)| {
        let mut w = index.snapshot().branch();
        edit(&mut w);
        let target = w.commit("edited");
        let moved = index.at(&target).unwrap();
        let fresh = max_flow(&target, "s", "t").unwrap();
        assert_eq!((moved.value(), side(&moved)), (0, side(&fresh)));
        moved.stats().clone()
    };
    // Nodes off the source side may go, and it may still grow.
    let s = at(&|g| {
        g.remove_node("x").unwrap();
        g.set_weight("a", "b", 1).unwrap();
        g.remove_edge("c", "t").unwrap();
        g.add_edge("b", "c", 1).unwrap();
    });
    assert!(s.reused_cut && s.mode == UpdateMode::Incremental, "{s:?}");
    // A node of the source side from which no arc led to another one of it.
    let s = at(&|g| g.remove_node("b").unwrap());
    assert!(s.reused_cut && s.phases == 0, "{s:?}");
    // Closing an arc within the source side: computing the side again is a solve from zero.
    for edit in [
        &|g: &mut Graph| g.remove_node("a").unwrap() as (),
        &|g: &mut Graph| g.set_weight("a", "b", 0).unwrap(),
    ] as [&dyn Fn(&mut Graph); 2]
    {
        let s = at(edit);
        assert_eq!(s.mode, UpdateMode::Rebuild, "{s:?}");
        assert!(s.reason.as_deref().unwrap().contains("cut nodes off"));
    }
}

#[test]
fn a_flow_that_is_cut_completely_is_solved_from_zero() {
    // Both units use a; removing it returns them to the source, and the way through b is found by
    // a search that has nothing to continue from.
    for directed in [true, false] {
        let mut g = Graph::new(directed);
        g.add_nodes(["s", "a", "b", "c", "t"]).unwrap();
        g.add_edges([("s", "a", 2), ("a", "t", 2)]).unwrap();
        g.add_edges([("s", "b", 1), ("b", "c", 1), ("c", "t", 0)])
            .unwrap();
        let policy = UpdatePolicy::Dynamic;
        let index = MaxFlow::build_with(&g.commit("a"), "s", "t", policy).unwrap();
        assert_eq!(index.value(), 2);
        let mut w = g.commit("").branch();
        w.remove_node("a").unwrap();
        let gone = index.at(&w.commit("no way")).unwrap();
        assert_eq!((gone.value(), gone.mode()), (0, UpdateMode::Incremental));
        g.remove_node("a").unwrap();
        g.set_weight("c", "t", 1).unwrap();
        let target = g.commit("b");
        let moved = index.at(&target).unwrap();
        let fresh = max_flow(&target, "s", "t").unwrap();
        let (s, f) = (moved.stats(), fresh.stats());
        assert_eq!((moved.value(), side(&moved)), (1, side(&fresh)));
        assert_eq!(moved.mode(), UpdateMode::Rebuild, "{s:?}");
        assert!(s.reason.as_deref().unwrap().contains("whole previous flow"));
        assert_eq!(
            (s.phases, s.augmenting_paths),
            (f.phases, f.augmenting_paths)
        );
        assert_eq!(s.scanned_edges, f.scanned_edges, "{s:?} vs {f:?}");
    }
}

#[test]
fn insertions_that_miss_the_sink_reuse_the_cut() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "b", "c", "d", "t"]).unwrap();
    g.add_edges([("s", "a", 5), ("a", "t", 1), ("s", "b", 2)])
        .unwrap();
    let v1 = MaxFlow::build(&g.commit(""), "s", "t").unwrap();
    assert_eq!(
        (v1.value(), side(&v1)),
        (1, vec!["a".into(), "b".into(), "s".into()])
    );
    // b -> c leaves the source side: c joins it, the sink stays unreachable.
    g.add_edge("b", "c", 3).unwrap();
    let v2 = v1.at(&g.commit("b -> c")).unwrap();
    let s2 = v2.stats();
    assert!(s2.reused_cut && s2.phases == 0, "{s2:?}");
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    assert_eq!(v2.value(), 1);
    assert_eq!(side(&v2), ["a", "b", "c", "s"]);
    // c -> t reaches the sink: Dinic continues from the previous flow.
    g.add_edge("c", "t", 4).unwrap();
    let v3 = v2.at(&g.commit("c -> t")).unwrap();
    let s3 = v3.stats();
    assert!(!s3.reused_cut && s3.augmenting_paths >= 1, "{s3:?}");
    assert_eq!((v3.value(), side(&v3)), (3, vec!["a".into(), "s".into()]));
    // An arc that does not leave the source side changes nothing and scans nothing.
    g.add_edge("d", "t", 9).unwrap();
    g.set_weight("c", "t", 6).unwrap();
    let v4 = v3.at(&g.commit("away from the cut")).unwrap();
    let s4 = v4.stats();
    assert!(s4.reused_cut && s4.scanned_edges == 0, "{s4:?}");
    assert_eq!((v4.value(), side(&v4)), (3, vec!["a".into(), "s".into()]));
    let fresh = MaxFlow::build(v4.snapshot(), "s", "t").unwrap();
    assert_eq!(
        (fresh.value(), fresh.source_side()),
        (v4.value(), v4.source_side())
    );
}

#[test]
fn errors_and_lineage_rules() {
    let mut g = Graph::directed();
    g.add_nodes(["s", "t", "x"]).unwrap();
    g.add_edge("s", "t", 1).unwrap();
    let base = g.commit("");
    assert!(matches!(
        max_flow(&base, "s", "s").unwrap_err(),
        Error::InvalidArgument(_)
    ));
    assert!(matches!(
        max_flow(&base, "s", "zz").unwrap_err(),
        Error::NodeNotFound(_)
    ));
    let index = max_flow(&base, "s", "t").unwrap();
    let mut no_sink = base.branch();
    no_sink.remove_node("t").unwrap();
    assert_eq!(
        index.at(&no_sink.commit("")).unwrap_err(),
        Error::SinkMissing("t".into())
    );
    let mut no_source = base.branch();
    no_source.remove_node("s").unwrap();
    assert_eq!(
        index.at(&no_source.commit("")).unwrap_err(),
        Error::SourceMissing("s".into())
    );
    let mut other = Graph::directed();
    other.add_nodes(["s", "t"]).unwrap();
    assert_eq!(
        index.at(&other.commit("")).unwrap_err(),
        Error::UnrelatedLineage
    );
    let mut sibling = base.branch();
    sibling.add_node("y").unwrap();
    let left = index.at(&sibling.commit("")).unwrap();
    assert!(matches!(
        left.at(&base).unwrap_err(),
        Error::NotDescendant { .. }
    ));
    assert_eq!((&*index.source(), &*index.sink()), ("s", "t"));
}

fn random_edit(
    rng: &mut Rng,
    g: &mut Graph,
    model: &mut Model,
    keep: &[&str],
    next_id: &mut usize,
) {
    let nodes: Vec<String> = model.nodes.iter().cloned().collect();
    match rng.below(12) {
        0 => {
            let id = format!("n{next_id:03}");
            *next_id += 1;
            g.add_node(&id).unwrap();
            model.nodes.insert(id);
        }
        1 => {
            let id = rng.pick(&nodes).clone();
            if !keep.contains(&id.as_str()) {
                g.remove_node(&id).unwrap();
                model.nodes.remove(&id);
                model.edges.retain(|(u, v), _| u != &id && v != &id);
            }
        }
        2 | 3 if !model.edges.is_empty() => {
            let keys: Vec<(String, String)> = model.edges.keys().cloned().collect();
            let (u, v) = rng.pick(&keys).clone();
            g.remove_edge(&u, &v).unwrap();
            model.edges.remove(&(u, v));
        }
        4..=6 if !model.edges.is_empty() => {
            let keys: Vec<(String, String)> = model.edges.keys().cloned().collect();
            let (u, v) = rng.pick(&keys).clone();
            let w = rng.below(9);
            g.set_weight(&u, &v, w).unwrap();
            model.edges.insert((u, v), w);
        }
        _ => {
            let (u, v) = (rng.pick(&nodes).clone(), rng.pick(&nodes).clone());
            let k = model.key(&u, &v);
            if let std::collections::btree_map::Entry::Vacant(e) = model.edges.entry(k) {
                let w = rng.below(9);
                g.add_edge(&u, &v, w).unwrap();
                e.insert(w);
            }
        }
    }
}

#[test]
fn random_histories_match_edmonds_karp_under_both_policies() {
    let mut totals = [0u64; 4];
    for directed in [true, false] {
        for seed in 0..50u64 {
            let mut rng = Rng::new(0xF10 + seed + 1000 * u64::from(directed));
            let mut model = common::random_model(&mut rng, directed, 9, 22, 8);
            for n in ["s", "t"] {
                model.nodes.insert(n.to_string());
            }
            for (u, v, w) in [
                ("s", "v000", 6),
                ("v001", "t", 6),
                ("s", "v002", 4),
                ("v003", "t", 4),
            ] {
                let k = model.key(u, v);
                model.edges.insert(k, w);
            }
            let mut g = model.build();
            let base = g.commit("base");
            let mut indexes = [
                MaxFlow::build(&base, "s", "t").unwrap(),
                MaxFlow::build_with(&base, "s", "t", UpdatePolicy::Dynamic).unwrap(),
            ];
            let mut history: Vec<Snapshot> = vec![base];
            let mut next_id = 0;
            for step in 0..20 {
                for _ in 0..1 + rng.below(3) {
                    random_edit(&mut rng, &mut g, &mut model, &["s", "t"], &mut next_id);
                }
                let snap = g.commit(&format!("step {step}"));
                for (i, index) in indexes.iter_mut().enumerate() {
                    let had_flow = index.value() > 0;
                    *index = index.at(&snap).unwrap();
                    // An update never solves from zero without saying so.
                    let s = index.stats();
                    if !had_flow && s.mode == UpdateMode::Incremental {
                        assert!(s.reused_cut && s.phases == 0 && index.value() == 0, "{s:?}");
                    }
                    check(
                        &model,
                        index,
                        "s",
                        "t",
                        &format!("{directed} seed {seed} step {step} {i}"),
                    );
                }
                let old = &history[rng.below(history.len() as u64) as usize];
                let jump = MaxFlow::build_with(old, "s", "t", UpdatePolicy::Dynamic)
                    .unwrap()
                    .at(&snap)
                    .unwrap();
                check(
                    &model,
                    &jump,
                    "s",
                    "t",
                    &format!("{directed} seed {seed} step {step} jump"),
                );
                let dynamic = &indexes[1];
                totals[0] += u64::from(dynamic.mode() == UpdateMode::Incremental);
                totals[1] += dynamic.stats().repaired_pairs;
                totals[2] += u64::from(indexes[0].mode() == UpdateMode::Incremental);
                totals[3] += dynamic.stats().augmenting_paths;
                history.push(snap);
            }
        }
    }
    assert!(totals.iter().all(|&x| x > 100), "{totals:?}");
}

#[test]
fn a_zero_flow_may_waste_more_than_an_eighth_of_the_next_level_search() {
    // The abandoned search reads the two entries of a and tests both neighbors: 4. The first
    // level search of the solve costs 8.
    let mut g = Graph::directed();
    g.add_nodes(["s", "a", "t"]).unwrap();
    g.add_edge("a", "t", 1).unwrap();
    let index = max_flow(&g.commit(""), "s", "t").unwrap();
    g.add_edge("s", "a", 1).unwrap();
    let target = g.commit("path");
    let moved = index.at(&target).unwrap();
    let fresh = max_flow(&target, "s", "t").unwrap();
    assert_eq!((moved.mode(), moved.value()), (UpdateMode::Rebuild, 1));
    assert_eq!(
        (moved.stats().scanned_edges, fresh.stats().scanned_edges),
        (16, 12)
    );

    // Skewed: s reaches 200 nodes without other arcs, and a dense group that stays unreachable
    // raises the average degree. The limit then allows a search through a whole group of 42 nodes
    // before the sink, although the level search that follows costs little more.
    let names = |c: char, n: usize| (0..n).map(|i| format!("{c}{i:03}")).collect::<Vec<_>>();
    let (near, dense, group) = (names('n', 200), names('d', 200), names('g', 42));
    let mut g = Graph::directed();
    g.add_nodes(["s", "t", "x", "y"]).unwrap();
    g.add_nodes(near.iter().chain(&dense).chain(&group))
        .unwrap();
    g.add_edges(near.iter().map(|x| ("s", x.as_str(), 1)))
        .unwrap();
    for (i, u) in dense.iter().enumerate() {
        g.add_edges((1..=120).map(|d| (u.as_str(), dense[(i + d) % 200].as_str(), 1)))
            .unwrap();
    }
    for u in &group {
        g.add_edges(
            group
                .iter()
                .filter(|v| *v != u)
                .map(|v| (u.as_str(), v.as_str(), 1)),
        )
        .unwrap();
    }
    g.add_edges([(group[41].as_str(), "x", 1), ("x", "y", 1), ("y", "t", 1)])
        .unwrap();
    let index = max_flow(&g.commit(""), "s", "t").unwrap();
    assert_eq!((index.value(), index.source_side().len()), (0, 201));
    g.add_edge("s", &group[0], 1).unwrap();
    let target = g.commit("into the group");
    let (n, m) = (target.node_count() as u64, target.edge_count() as u64);
    let limit = 201 * m / (2 * n);
    assert!(limit > 4_096, "{limit}");
    let moved = index.at(&target).unwrap();
    let fresh = max_flow(&target, "s", "t").unwrap();
    let waste = moved.stats().scanned_edges - fresh.stats().scanned_edges;
    assert_eq!(moved.mode(), UpdateMode::Rebuild);
    assert!(4_096 < waste && waste <= limit, "{waste} of {limit}");
    assert!(
        8 * waste > fresh.stats().scanned_edges,
        "{waste} of {:?}",
        fresh.stats()
    );
    check_equal(&moved, &fresh);
}

fn check_equal(a: &MaxFlow, b: &MaxFlow) {
    assert_eq!((a.value(), a.source_side()), (b.value(), b.source_side()));
}

#[test]
fn a_grown_cut_costs_the_lists_of_the_nodes_found() {
    // One node joins the source side each time; both its lists are read, and all neighbors tested.
    for (n, scanned) in [(1, 4), (32, 66), (2_048, 4_098)] {
        let leaves: Vec<String> = (0..n).map(|i| format!("x{i:04}")).collect();
        let mut g = Graph::directed();
        g.add_nodes(["s", "t", "a"]).unwrap();
        g.add_nodes(&leaves).unwrap();
        g.add_edge("s", "t", 1).unwrap();
        g.add_edges(leaves.iter().map(|x| (x.as_str(), "a", 1)))
            .unwrap();
        let index = max_flow(&g.commit(""), "s", "t").unwrap();
        g.add_edge("s", "a", 1).unwrap();
        let target = g.commit("one more node");
        let moved = index.at(&target).unwrap();
        let s = moved.stats();
        assert!(s.reused_cut, "{s:?}");
        assert_eq!((s.phases, s.scanned_edges), (0, scanned), "{n}");
        assert_eq!(side(&moved), ["a", "s"]);
        check_equal(&moved, &max_flow(&target, "s", "t").unwrap());
    }
}

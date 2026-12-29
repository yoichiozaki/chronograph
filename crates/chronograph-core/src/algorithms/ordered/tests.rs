//! Tests of the ordered searches against definitions on small graphs. That they choose as NetworkX does
//! is tested against NetworkX itself, through the Python package.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::*;
use crate::Error;
use crate::algorithms::rng::Rng;

/// Random numbers for small graphs.
struct Random(Rng);

impl Random {
    fn new(seed: u64) -> Random {
        Random(Rng::new(seed))
    }

    fn below(&mut self, n: usize) -> usize {
        self.0.below(n as u64) as usize
    }
}

/// A graph whose lists are in a random order.
struct Case {
    directed: bool,
    out: NeighborLists,
    inc: NeighborLists,
    /// The edges, an undirected one in both directions.
    edges: BTreeSet<(u32, u32)>,
    n: usize,
}

fn lists(n: usize, edges: &[(u32, u32)]) -> NeighborLists {
    let mut offsets = vec![0];
    let mut targets = Vec::new();
    for u in 0..n as u32 {
        targets.extend(edges.iter().filter(|e| e.0 == u).map(|e| e.1));
        offsets.push(targets.len());
    }
    NeighborLists::new(offsets, targets).unwrap()
}

impl Case {
    fn new(n: usize, directed: bool, mut edges: Vec<(u32, u32)>) -> Case {
        let mut back: Vec<(u32, u32)> = edges.iter().map(|&(u, v)| (v, u)).collect();
        if !directed {
            back.retain(|&(u, v)| u != v);
            edges.extend(&back);
            back.clone_from(&edges);
        }
        let case = Case {
            directed,
            out: lists(n, &edges),
            inc: lists(n, &back),
            edges: edges.iter().copied().collect(),
            n,
        };
        assert_eq!(case.edges.len(), edges.len());
        case
    }

    /// A random graph with at most `nodes` nodes.
    fn random(rng: &mut Random, nodes: usize, directed: bool) -> Case {
        let n = 1 + rng.below(nodes);
        let share = 1 + rng.below(4);
        let mut edges = Vec::new();
        for u in 0..n as u32 {
            for v in 0..n as u32 {
                if (directed || u <= v) && rng.below(6) < share && (u != v || rng.below(3) == 0) {
                    let turned = !directed && rng.below(2) == 0;
                    edges.push(if turned { (v, u) } else { (u, v) });
                }
            }
        }
        rng.0.shuffle(&mut edges);
        Case::new(n, directed, edges)
    }

    fn g(&self) -> Neighbors<'_> {
        self.out.view()
    }

    fn rev(&self) -> Neighbors<'_> {
        self.inc.view()
    }

    /// A cost for every edge, beside the outgoing and beside the incoming lists.
    fn costs<C: Copy>(&self, mut cost: impl FnMut(u32, u32) -> C) -> (Vec<C>, Vec<C>) {
        let mut known: BTreeMap<(u32, u32), C> = BTreeMap::new();
        let mut of = |u: u32, v: u32| {
            let key = if self.directed || u <= v {
                (u, v)
            } else {
                (v, u)
            };
            *known.entry(key).or_insert_with(|| cost(key.0, key.1))
        };
        let (mut out, mut inc) = (Vec::new(), Vec::new());
        for u in 0..self.n {
            out.extend(self.g().of(u).iter().map(|&v| of(u as u32, v)));
        }
        for v in 0..self.n {
            inc.extend(self.rev().of(v).iter().map(|&u| of(u, v as u32)));
        }
        (out, inc)
    }

    /// For every pair of nodes whether a path leads from the first to the second.
    fn reach(&self) -> Vec<Vec<bool>> {
        let mut reach = vec![vec![false; self.n]; self.n];
        for (v, row) in reach.iter_mut().enumerate() {
            row[v] = true;
        }
        for &(u, v) in &self.edges {
            reach[u as usize][v as usize] = true;
        }
        for w in 0..self.n {
            for u in 0..self.n {
                for v in 0..self.n {
                    reach[u][v] |= reach[u][w] && reach[w][v];
                }
            }
        }
        reach
    }

    /// All simple paths from `s`, by definition.
    fn simple(&self, s: usize) -> Vec<Vec<u32>> {
        let mut all = vec![vec![s as u32]];
        let mut i = 0;
        while i < all.len() {
            for v in 0..self.n as u32 {
                let path = &all[i];
                if self.edges.contains(&(end(path), v)) && !path.contains(&v) {
                    all.push([path.as_slice(), &[v]].concat());
                }
            }
            i += 1;
        }
        all
    }

    /// The graph with those of its edges that `keep` wants.
    fn part(&self, keep: impl Fn(u32, u32) -> bool) -> Case {
        let edges = self.edges.iter().copied();
        let once = edges.filter(|&(u, v)| self.directed || u <= v);
        let kept = once.filter(|&(u, v)| keep(u, v)).collect();
        Case::new(self.n, self.directed, kept)
    }
}

fn end(path: &[u32]) -> u32 {
    path[path.len() - 1]
}

/// Random graphs, every other one directed, each with a source of random numbers.
fn cases(seed: u64, count: usize, nodes: usize) -> impl Iterator<Item = (Case, Random)> {
    let mut rng = Random::new(seed);
    (0..count).map(move |i| {
        let case = Case::random(&mut rng, nodes, i % 2 == 0);
        (case, Random::new(rng.0.next_u64()))
    })
}

fn cost_of<C: Cost>(case: &Case, costs: &[C], path: &[u32]) -> C::Sum {
    let along = costs_along(case.g(), costs, path).unwrap().unwrap();
    along.iter().fold(C::Sum::default(), |sum, c| c.after(sum))
}

/// The cost of the best simple path from `s` to every node, by definition.
fn best<C: Cost>(case: &Case, costs: &[C], s: usize) -> Vec<Option<C::Sum>> {
    let mut best: Vec<Option<C::Sum>> = vec![None; case.n];
    for path in case.simple(s) {
        let cost = cost_of(case, costs, &path);
        let own = &mut best[end(&path) as usize];
        if own.is_none_or(|own| cost < own) {
            *own = Some(cost);
        }
    }
    best
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

#[test]
fn lists_and_arguments_are_checked() {
    for (offsets, targets) in [
        (vec![], vec![]),
        (vec![1, 1], vec![0]),
        (vec![0, 1], vec![]),
        (vec![0, 2, 1, 2], vec![0, 0]),
        (vec![0, 1], vec![1]),
    ] {
        let error = NeighborLists::new(offsets, targets).unwrap_err();
        assert!(matches!(error, Error::InvalidArgument(_)));
    }
    let case = Case::new(3, true, vec![(0, 1), (1, 2)]);
    let (g, rev) = (case.g(), case.rev());
    let empty = NeighborLists::new(vec![0], vec![]).unwrap();
    let invalid = |r: Result<()>| assert!(matches!(r, Err(Error::InvalidArgument(_))));
    invalid(bfs_edges(g, 3, None).map(drop));
    invalid(bfs_layers(g, &[0, 7]).map(drop));
    invalid(bfs_labeled_edges(g, true, &[3]).map(drop));
    invalid(dfs_edges(g, Some(3), None).map(drop));
    invalid(component_of(g, Some(rev), 3).map(drop));
    invalid(bidirectional_path(g, rev, 0, 3).map(drop));
    invalid(dijkstra(g, &[1u64], &[0], None, None).map(drop));
    invalid(dijkstra(g, &[1u64, 1], &[3], None, None).map(drop));
    invalid(bidirectional_dijkstra((g, &[1u64, 1]), (rev, &[1]), 0, 1).map(drop));
    invalid(bellman_ford(g, &[1u64, 1, 1], &[0], true).map(drop));
    invalid(floyd_warshall(g, &[1.5]).map(drop));
    invalid(betweenness::<u64>(g, None, &[3], None, Counted::Nodes).map(drop));
    invalid(betweenness::<u64>(g, None, &[0], Some(&[3]), Counted::Nodes).map(drop));
    invalid(kruskal(3, &[(0, 1)], &[1u64, 2], false).map(drop));
    invalid(kruskal(1, &[(0, 1)], &[1u64], false).map(drop));
    invalid(ranked_topological_sort(g, &[0]).map(drop));
    invalid(longest_path(rev, &[1i64, 1], &[0, 5, 1]).map(drop));
    invalid(costs_along(g, &[1i64, 1], &[0, 5]).map(drop));
    invalid(SimplePaths::new(g, 0, &[3], None).map(drop));
    invalid(CheapestPaths::<u64>::new(g, true, 3, 0).map(drop));
    invalid(g.opposites(g).map(drop));
    invalid(g.opposites(empty.view()).map(drop));
    invalid(period(empty.view()).map(drop));
}

#[test]
fn whole_numbers_and_floats_compare_by_their_exact_values() {
    let (int, float) = (Total::Int, Total::Float);
    let edge = 1i128 << 53;
    assert!(int(edge + 1) > float(edge as f64) && float(edge as f64) < int(edge + 1));
    assert!(int(edge) == float(edge as f64));
    assert!(int(3) > float(2.5) && int(-3) < float(-2.5) && int(-2) > float(-2.5));
    assert!(int(i128::MAX) < float(f64::INFINITY) && int(i128::MIN) > float(f64::NEG_INFINITY));
    let beyond = 2f64.powi(127);
    assert!(int(i128::MAX) < float(beyond) && int(i128::MIN) == float(-beyond));
    assert!(int(0) != float(f64::NAN) && int(0).partial_cmp(&float(f64::NAN)).is_none());
    assert_eq!(int(2) + int(3), int(5));
    assert!(matches!(int(1) + float(0.0), Total::Float(1.0)));
    assert!(matches!(Total::from(Number::Int(-4)), Total::Int(-4)));
    assert_eq!(Total::from(Number::Float(0.5)).as_f64(), 0.5);
}

#[test]
fn opposites_lead_to_the_other_end_and_back() {
    for (case, _) in cases(1, 60, 7) {
        let (g, rev) = (case.g(), case.rev());
        let there = g.opposites(rev).unwrap();
        let back = rev.opposites(g).unwrap();
        for v in 0..case.n {
            for (&u, k) in g.of(v).iter().zip(g.entries(v)) {
                let own = there[k];
                assert!(rev.entries(u as usize).contains(&own));
                assert_eq!(back[own], k);
            }
        }
    }
}

#[test]
fn breadth_first_searches_find_the_nearest_nodes_first() {
    for (case, mut rng) in cases(2, 120, 8) {
        let g = case.g();
        let s = rng.below(case.n);
        let away = best(&case, &vec![1u64; g.entry_count()], s);
        for limit in [None, Some(rng.below(4))] {
            let edges = bfs_edges(g, s, limit).unwrap();
            let found = hops(g, s, limit).unwrap();
            let order: Vec<u32> = found.iter().map(|f| f.0).collect();
            assert_eq!(order[0], s as u32);
            assert_eq!(order[1..], edges.iter().map(|e| e.1).collect::<Vec<_>>());
            for &(v, h) in &found {
                assert_eq!(away[v as usize], Some(i128::from(h)));
            }
            let near = |h: &&i128| limit.is_none_or(|limit| **h <= limit as i128);
            assert_eq!(found.len(), away.iter().flatten().filter(near).count());
            // By definition: a node comes when the first of those found before it lists it.
            let mut seen = vec![s as u32];
            let mut expected = Vec::new();
            for (i, &u) in order.iter().enumerate() {
                for &v in g.of(u as usize) {
                    let near = limit.is_none_or(|limit| (found[i].1 as usize) < limit);
                    if near && !seen.contains(&v) {
                        seen.push(v);
                        expected.push((u, v));
                    }
                }
            }
            assert_eq!(edges, expected);
        }
        let layers = bfs_layers(g, &[s as u32]).unwrap();
        let mut found = hops(g, s, None).unwrap().into_iter();
        for (h, layer) in (0..).zip(&layers) {
            assert!(!layer.is_empty());
            assert!(layer.iter().all(|&v| found.next() == Some((v, h))));
        }
        assert_eq!(found.next(), None);
        let (every, distances) = bfs_all_predecessors(g, s, None).unwrap();
        assert!(
            every
                .nodes
                .iter()
                .copied()
                .zip(distances)
                .eq(hops(g, s, None).unwrap())
        );
        for (v, away_from) in away.iter().enumerate() {
            let place = every.place(v);
            assert_eq!(place.is_some(), away_from.is_some());
            let one_less = away_from.map(|h| h - 1);
            let expected = every
                .nodes
                .iter()
                .filter(|&&u| case.edges.contains(&(u, v as u32)) && away[u as usize] == one_less);
            assert!(place.is_none_or(|place| every.of(place).eq(expected.copied())));
        }
        let t = rng.below(case.n);
        let path = bidirectional_path(g, case.rev(), s, t).unwrap();
        assert_eq!(path.as_ref().map(|p| p.len() as i128 - 1), away[t]);
        if let Some(path) = path {
            assert_eq!((path[0], end(&path)), (s as u32, t as u32));
            assert!(
                costs_along(g, &vec![1u64; g.entry_count()], &path)
                    .unwrap()
                    .is_some()
            );
        }
    }
}

#[test]
fn depth_first_searches_are_the_recursion_that_defines_them() {
    /// What the search looks like as a recursion, with every step.
    fn visit(
        g: Neighbors<'_>,
        u: u32,
        depth: usize,
        seen: &mut Vec<u32>,
        steps: &mut Vec<(u32, u32, DfsLabel)>,
    ) {
        for &v in g.of(u as usize) {
            if seen.contains(&v) {
                steps.push((u, v, DfsLabel::Nontree));
                continue;
            }
            seen.push(v);
            steps.push((u, v, DfsLabel::Forward));
            if depth > 1 {
                visit(g, v, depth - 1, seen, steps);
                steps.push((u, v, DfsLabel::Reverse));
            } else {
                steps.push((u, v, DfsLabel::ReverseDepthLimit));
            }
        }
    }
    for (case, mut rng) in cases(3, 120, 8) {
        let g = case.g();
        let limit = [None, Some(1 + rng.below(3))][rng.below(2)];
        let source = [None, Some(rng.below(case.n))][rng.below(2)];
        let (mut seen, mut steps) = (Vec::new(), Vec::new());
        for s in source.map_or(0..case.n, |s| s..s + 1) {
            let s = s as u32;
            if !seen.contains(&s) {
                seen.push(s);
                steps.push((s, s, DfsLabel::Forward));
                visit(g, s, limit.unwrap_or(case.n), &mut seen, &mut steps);
                steps.push((s, s, DfsLabel::Reverse));
            }
        }
        assert_eq!(dfs_labeled_edges(g, source, limit).unwrap(), steps);
        assert_eq!(dfs_preorder(g, source, limit).unwrap(), seen);
        let done = steps
            .iter()
            .filter(|s| s.2 == DfsLabel::Reverse)
            .map(|s| s.1);
        assert!(
            dfs_postorder(g, source, limit)
                .unwrap()
                .into_iter()
                .eq(done)
        );
        let tree = steps
            .iter()
            .filter(|s| s.2 == DfsLabel::Forward && s.0 != s.1);
        assert!(
            dfs_edges(g, source, limit)
                .unwrap()
                .into_iter()
                .eq(tree.map(|s| (s.0, s.1)))
        );
    }
}

#[test]
fn labels_say_what_an_edge_is_to_a_breadth_first_search() {
    for (case, mut rng) in cases(4, 80, 7) {
        let g = case.g();
        let s = rng.below(case.n);
        let depth: BTreeMap<u32, u32> = hops(g, s, None).unwrap().into_iter().collect();
        let labels = bfs_labeled_edges(g, case.directed, &[s as u32]).unwrap();
        let mut met = BTreeSet::new();
        for &(u, v, label) in &labels {
            let expected = match depth[&v].cmp(&depth[&u]) {
                Ordering::Less => BfsLabel::Reverse,
                Ordering::Equal => BfsLabel::Level,
                Ordering::Greater if label == BfsLabel::Tree => BfsLabel::Tree,
                Ordering::Greater => BfsLabel::Forward,
            };
            assert_eq!(label, expected);
            assert!(case.directed || label != BfsLabel::Reverse);
            assert!(met.insert((u, v)) && (case.directed || u == v || !met.contains(&(v, u))));
        }
        let there = case.edges.iter().filter(|e| depth.contains_key(&e.0));
        assert_eq!(
            met.len(),
            there.filter(|e| case.directed || e.0 <= e.1).count()
        );
        let tree = labels.iter().filter(|l| l.2 == BfsLabel::Tree);
        assert!(
            bfs_edges(g, s, None)
                .unwrap()
                .into_iter()
                .eq(tree.map(|l| (l.0, l.1)))
        );
    }
}

/// The shortest paths by every method against all simple paths.
fn shortest_paths_are_the_best_simple_paths<C: Cost>(
    seed: u64,
    mut cost: impl FnMut(&mut Random) -> C,
) {
    for (case, mut rng) in cases(seed, 50, 6) {
        let (out, inc) = case.costs(|_, _| cost(&mut rng));
        let (g, rev) = (case.g(), case.rev());
        let table = floyd_warshall(g, &out).unwrap().unwrap();
        for s in 0..case.n {
            let from = [s as u32];
            let best = best(&case, &out, s);
            let found = dijkstra(g, &out, &from, None, None).unwrap();
            assert!(found.distances.is_sorted());
            let relaxed = bellman_ford(g, &out, &from, true).unwrap();
            assert_eq!(relaxed.negative_cycle, None);
            let (every, distances) = dijkstra_all_predecessors(g, &out, s, None).unwrap();
            assert!(
                distances
                    .iter()
                    .map(|d| d.0)
                    .eq(found.nodes.iter().copied())
            );
            let every = Arc::new(every);
            for t in 0..case.n {
                assert_eq!(found.distance(t), best[t]);
                assert_eq!(table.distances[s * case.n + t], best[t]);
                let nodes = &relaxed.predecessors.nodes;
                let place = nodes.iter().position(|&v| v as usize == t);
                assert_eq!(place.map(|i| relaxed.distances[i]), best[t]);
                let one = dijkstra(g, &out, &from, None, Some(t)).unwrap();
                assert_eq!(one.path(t), found.path(t));
                let both = bidirectional_dijkstra((g, &out), (rev, &inc), s, t).unwrap();
                assert_eq!(both.as_ref().map(|b| b.0), best[t]);
                let zero = |_| Ok::<_, Error>(Total::default());
                let star = astar(g, &out, (s, t), None, zero).unwrap();
                for path in [found.path(t), both.map(|b| b.1), star] {
                    assert_eq!(path.as_ref().map(|p| cost_of(&case, &out, p)), best[t]);
                    if let Some(path) = path {
                        assert_eq!((path[0], end(&path)), (s as u32, t as u32));
                    }
                }
                let limit = found.distances[rng.below(found.distances.len())];
                let near = dijkstra(g, &out, &from, Some(limit), None).unwrap();
                assert_eq!(near.distance(t), best[t].filter(|&d| d <= limit));

                let place = every.place(t);
                assert_eq!(place.is_some(), best[t].is_some());
                let paths = place.map(|place| ShortestPaths::new(every.clone(), place));
                let all: BTreeSet<Vec<u32>> = paths.into_iter().flatten().collect();
                let simple = case.simple(s).into_iter().filter(|p| end(p) as usize == t);
                let shortest = simple.filter(|p| Some(cost_of(&case, &out, p)) == best[t]);
                assert_eq!(all, shortest.collect());
            }
        }
    }
}

#[test]
fn shortest_paths_of_whole_costs() {
    shortest_paths_are_the_best_simple_paths(5, |rng| rng.below(5) as u64);
    shortest_paths_are_the_best_simple_paths(6, |rng| u64::MAX - rng.below(3) as u64);
}

#[test]
fn shortest_paths_of_real_and_mixed_costs() {
    // The sums of eighths do not round.
    shortest_paths_are_the_best_simple_paths(7, |rng| rng.below(20) as f64 / 8.0);
    shortest_paths_are_the_best_simple_paths(8, |rng| match rng.below(20) {
        x if x % 2 == 0 => Number::Int(x as i64),
        x => Number::Float(x as f64 / 8.0),
    });
}

#[test]
fn negative_costs_are_exact_and_negative_cycles_are_found() {
    let mut cycles = 0;
    for (case, mut rng) in cases(9, 200, 5) {
        let (out, _) = case.costs(|_, _| rng.below(9) as i64 - 2);
        let g = case.g();
        // By definition: a cycle is a simple path and the edge back.
        let negative = (0..case.n).flat_map(|s| case.simple(s)).any(|mut path| {
            path.push(path[0]);
            let along = costs_along(g, &out, &path).unwrap();
            along.is_some_and(|costs| costs.iter().sum::<i64>() < 0)
        });
        cycles += usize::from(negative);
        let table = floyd_warshall(g, &out).unwrap();
        assert_eq!(table.is_none(), negative);
        let everywhere: Vec<u32> = (0..case.n as u32).collect();
        for early in [false, true] {
            let all = bellman_ford(g, &out, &everywhere, early).unwrap();
            assert_eq!(all.negative_cycle.is_some(), negative);
        }
        let Some(table) = table else { continue };
        for s in 0..case.n {
            let best = best(&case, &out, s);
            assert_eq!(table.distances[s * case.n..][..case.n], best);
            let relaxed = bellman_ford(g, &out, &[s as u32], true).unwrap();
            assert_eq!(relaxed.distances.len(), best.iter().flatten().count());
            for (&v, &d) in relaxed.predecessors.nodes.iter().zip(&relaxed.distances) {
                assert_eq!(best[v as usize], Some(d));
            }
            let mut found: Vec<u32> = table.found[s].clone();
            found.sort_unstable();
            for t in 0..case.n {
                let last = table.previous[s * case.n + t];
                assert_eq!(last != NO_NODE, found.binary_search(&(t as u32)).is_ok());
                assert!(last != NO_NODE || t == s || best[t].is_none());
                if last != NO_NODE && t != s {
                    let step = cost_of(&case, &out, &[last, t as u32]);
                    assert_eq!(best[last as usize].map(|d| d + step), best[t]);
                }
            }
        }
    }
    assert!((30..170).contains(&cycles), "{cycles}");
}

#[test]
fn infinite_costs_lead_nowhere_and_negative_cycles_do_not_overflow() {
    let case = Case::new(3, true, vec![(0, 1), (1, 2)]);
    let costs = [f64::INFINITY, 1.0];
    let table = floyd_warshall(case.g(), &costs).unwrap().unwrap();
    assert_eq!(table.distances[..3], [Some(0.0), Some(f64::INFINITY), None]);
    assert_eq!(table.found[0], [1]);
    let relaxed = bellman_ford(case.g(), &costs, &[0], true).unwrap();
    assert_eq!(relaxed.predecessors.nodes, [0]);
    // Without an early end, every node would double what a round takes away.
    let n = 200u32;
    let pairs = (0..n).flat_map(|u| (0..n).map(move |v| (u, v)));
    let case = Case::new(n as usize, true, pairs.filter(|e| e.0 != e.1).collect());
    let costs = vec![i64::MIN; case.g().entry_count()];
    assert_eq!(floyd_warshall(case.g(), &costs).unwrap(), None);
    let relaxed = bellman_ford(case.g(), &costs, &[0], false).unwrap();
    assert!(relaxed.negative_cycle.is_some());
}

#[test]
fn among_equal_distances_the_first_one_found_counts() {
    // 0 lists 3 before 1 and 2, and 3 lists 4 before 1 does: so NetworkX goes through them.
    let case = Case::new(5, true, vec![(0, 3), (0, 1), (0, 2), (1, 4), (3, 4)]);
    let found = dijkstra(case.g(), &[1u64; 5], &[0], None, None).unwrap();
    assert_eq!(found.nodes, [0, 3, 1, 2, 4]);
    assert_eq!(found.previous, [NO_NODE, 0, 0, 0, 1]);
    let (every, _) = dijkstra_all_predecessors(case.g(), &[1u64; 5], 0, None).unwrap();
    assert_eq!(every.of(4).collect::<Vec<_>>(), [3, 1]);
    assert_eq!(
        hops(case.g(), 0, None).unwrap()[1..4],
        [(3, 1), (1, 1), (2, 1)]
    );
}

#[test]
fn searches_from_both_ends_keep_a_path_or_the_node_where_they_met() {
    // From 1 to 3, the way over 2 is the shorter one: 1.4 + 0.2 is a little less than 1.6. The whole path costs
    // 2.7 either way.
    let edges = vec![(0, 1), (1, 3), (1, 2), (2, 3)];
    let case = Case::new(4, true, edges);
    let cost = |u: usize, v: u32| match (u, v) {
        (0, _) => 1.1,
        (1, 3) => 1.6,
        (1, _) => 0.2,
        _ => 1.4,
    };
    let costs_of = |g: Neighbors<'_>, turned: bool| -> Vec<f64> {
        let own = |v: usize| g.of(v).iter().map(move |&w| (v, w));
        let turn = |(v, w): (usize, u32)| {
            if turned {
                cost(w as usize, v as u32)
            } else {
                cost(v, w)
            }
        };
        (0..4).flat_map(own).map(turn).collect()
    };
    let (out, inc) = (case.g(), case.rev());
    let (a, b) = (costs_of(out, false), costs_of(inc, true));
    let (whole, path) = bidirectional_dijkstra((out, &a), (inc, &b), 0, 3)
        .unwrap()
        .unwrap();
    assert_eq!((whole, path), (2.7, vec![0, 1, 2, 3]));
    let mut paths = CheapestPaths::new(out, true, 0, 3).unwrap();
    let mut next = || {
        let sum = |costs: &[f64]| Ok::<_, crate::Error>(costs.iter().sum::<f64>());
        paths.next_by_cost((out, &a), (inc, &b), sum).unwrap()
    };
    assert_eq!(next(), Some(vec![0, 1, 3]));
    assert_eq!(next(), Some(vec![0, 1, 2, 3]));
    assert_eq!(next(), None);
}

#[test]
fn a_shorter_way_to_a_known_node_is_an_error() {
    let case = Case::new(3, true, vec![(0, 1), (0, 2), (2, 1)]);
    let (out, inc) = case.costs(|u, v| match (u, v) {
        (0, 1) => 1i64,
        (0, 2) => 3,
        _ => -5,
    });
    let g = case.g();
    let contradictory = |r: Result<()>| {
        assert!(matches!(r, Err(Error::InvalidArgument(m)) if m.contains("contradictory")));
    };
    contradictory(dijkstra(g, &out, &[0], None, None).map(drop));
    contradictory(dijkstra_all_predecessors(g, &out, 0, None).map(drop));
    contradictory(reach_by_cost(g, &out, &[0]).map(drop));
    let late = |v| Ok::<_, Error>(Total::Int(if v == 1 { 10 } else { 0 }));
    contradictory(astar(g, &out, (0, 1), None, late).map(drop));
    assert_eq!(
        bellman_ford(g, &out, &[0], true).unwrap().distances,
        [0, -2, 3]
    );
    let own = bidirectional_dijkstra((g, &out), (case.rev(), &inc), 0, 0).unwrap();
    assert_eq!(own, Some((0, vec![0])));
}

#[test]
fn estimates_shorten_the_search_and_errors_of_the_caller_end_it() {
    // A row of nodes, with the source in the middle.
    let case = Case::new(40, false, (1..40).map(|v| (v - 1, v)).collect());
    let costs = vec![1u64; case.g().entry_count()];
    let mut asked = 0;
    let path = astar(case.g(), &costs, (20, 30), None, |v| {
        asked += 1;
        Ok::<_, Error>(Total::Int(v.abs_diff(30) as i128))
    });
    assert_eq!(path.unwrap().unwrap(), (20..=30).collect::<Vec<u32>>());
    assert!(asked < 15, "{asked}");
    for (cutoff, found) in [(9, false), (10, true)] {
        let zero = |_| Ok::<_, Error>(Total::Int(0));
        let path = astar(case.g(), &costs, (20, 30), Some(Total::Int(cutoff)), zero);
        assert_eq!(path.unwrap().is_some(), found);
    }
    let failed = astar(case.g(), &costs, (20, 30), None, |_| {
        Err(Error::CapacityExceeded)
    });
    assert!(matches!(failed, Err(Error::CapacityExceeded)));
}

#[test]
fn simple_paths_are_all_there_are_once_each() {
    for (case, mut rng) in cases(10, 100, 6) {
        let g = case.g();
        let s = rng.below(case.n);
        let nodes = 0..case.n as u32;
        let targets: Vec<u32> = nodes.filter(|_| rng.below(3) == 0).collect();
        let cutoff = [None, Some(rng.below(4))][rng.below(2)];
        let mut paths = SimplePaths::new(g, s, &targets, cutoff).unwrap();
        let mut found = Vec::new();
        while let Some(entries) = paths.next(g) {
            let mut path = vec![s as u32];
            for k in entries {
                let own = g.entries(end(&path) as usize);
                assert!(own.contains(&k));
                path.push(g.of(end(&path) as usize)[k - own.start]);
            }
            found.push(path);
        }
        assert_eq!(paths.next(g), None);
        let count = found.len();
        let found: BTreeSet<Vec<u32>> = found.into_iter().collect();
        assert_eq!(found.len(), count);
        let expected = case.simple(s).into_iter().filter(|p| {
            targets.contains(&end(p)) && cutoff.is_none_or(|limit| p.len() <= limit + 1)
        });
        assert_eq!(found, expected.collect());
    }
    // Two edges between the same nodes make two paths.
    let double = NeighborLists::new(vec![0, 2, 2], vec![1, 1]).unwrap();
    let mut paths = SimplePaths::new(double.view(), 0, &[1], None).unwrap();
    let all: Vec<_> = std::iter::from_fn(|| paths.next(double.view())).collect();
    assert_eq!(all, [[0], [1]]);
}

#[test]
fn cheapest_paths_come_in_the_order_of_their_costs() {
    for (case, mut rng) in cases(11, 100, 6) {
        let (g, rev) = (case.g(), case.rev());
        let (out, inc) = case.costs(|_, _| rng.below(4) as u64);
        let (s, t) = (rng.below(case.n), rng.below(case.n));
        let simple = case.simple(s).into_iter();
        let expected: BTreeSet<Vec<u32>> = simple.filter(|p| end(p) as usize == t).collect();
        let mut paths = CheapestPaths::new(g, case.directed, s, t).unwrap();
        let by_hops = std::iter::from_fn(|| paths.next_by_hops(g, rev).unwrap());
        let by_hops: Vec<Vec<u32>> = by_hops.collect();
        assert!(by_hops.iter().map(Vec::len).is_sorted());
        let mut paths = CheapestPaths::new(g, case.directed, s, t).unwrap();
        let sum = |costs: &[u64]| Ok::<_, Error>(costs.iter().map(|&c| i128::from(c)).sum());
        let next = || paths.next_by_cost((g, &out), (rev, &inc), sum).unwrap();
        let by_cost: Vec<Vec<u32>> = std::iter::from_fn(next).collect();
        assert!(by_cost.iter().map(|p| cost_of(&case, &out, p)).is_sorted());
        for paths in [by_hops, by_cost] {
            assert_eq!(paths.len(), expected.len());
            assert_eq!(paths.into_iter().collect::<BTreeSet<_>>(), expected);
        }
    }
}

#[test]
fn an_error_ends_the_cheapest_paths() {
    let case = Case::new(3, true, vec![(0, 1), (1, 2), (0, 2)]);
    let (out, inc) = case.costs(|_, _| 1.5);
    let mut paths = CheapestPaths::new(case.g(), true, 0, 2).unwrap();
    let mut next = |fail: bool| {
        paths.next_by_cost((case.g(), &out[..]), (case.rev(), &inc[..]), |costs| {
            if fail {
                Err(Error::CapacityExceeded)
            } else {
                Ok(costs.iter().sum())
            }
        })
    };
    assert_eq!(next(false).unwrap(), Some(vec![0, 2]));
    assert!(next(true).is_err());
    assert_eq!(next(false).unwrap(), None);
}

#[test]
fn betweenness_counts_the_shortest_paths() {
    for (case, mut rng) in cases(12, 60, 6) {
        let g = case.g();
        let (costs, _) = case.costs(|_, _| 1 + rng.below(3) as u64);
        let everywhere: Vec<u32> = (0..case.n as u32).collect();
        let mut some = everywhere.clone();
        some.retain(|_| rng.below(4) != 0);
        for costs in [None, Some(&costs[..])] {
            let ones = vec![1u64; g.entry_count()];
            let lengths = costs.unwrap_or(&ones);
            let mut nodes = vec![0.0; case.n];
            let mut ends = vec![0.0; case.n];
            let mut entries = vec![0.0; g.entry_count()];
            for &s in &some {
                let (every, _) = dijkstra_all_predecessors(g, lengths, s as usize, None).unwrap();
                let every = Arc::new(every);
                for &t in everywhere.iter().filter(|&&t| t != s) {
                    let place = every.place(t as usize);
                    let paths = place.map(|place| ShortestPaths::new(every.clone(), place));
                    let paths: Vec<Vec<u32>> = paths.into_iter().flatten().collect();
                    let share = 1.0 / paths.len() as f64;
                    for path in &paths {
                        for &v in &path[1..path.len() - 1] {
                            nodes[v as usize] += share;
                        }
                        for &v in path {
                            ends[v as usize] += share;
                        }
                        for step in path.windows(2) {
                            let list = g.of(step[0] as usize);
                            let k = list.iter().position(|&w| w == step[1]).unwrap();
                            entries[g.entries(step[0] as usize).start + k] += share;
                        }
                    }
                }
            }
            for (counted, targets, expected) in [
                (Counted::Nodes, None, &nodes),
                (Counted::Nodes, Some(&everywhere[..]), &nodes),
                (Counted::NodesAndEnds, None, &ends),
                (Counted::Entries, None, &entries),
                (Counted::Entries, Some(&everywhere[..]), &entries),
            ] {
                let found = betweenness(g, costs, &some, targets, counted).unwrap();
                assert_eq!(found.len(), expected.len());
                for (a, b) in found.iter().zip(expected) {
                    assert!((a - b).abs() < 1e-9, "{found:?} {expected:?}");
                }
            }
        }
    }
}

#[test]
fn distances_add_up() {
    for (case, mut rng) in cases(13, 40, 8) {
        let g = case.g();
        let (costs, _) = case.costs(|_, _| rng.below(4) as u64);
        let everywhere: Vec<u32> = (0..case.n as u32).collect();
        let ones = vec![1u64; g.entry_count()];
        let by_hops = reach_by_hops(g, &everywhere).unwrap();
        let by_cost = reach_by_cost(g, &costs, &everywhere).unwrap();
        for s in 0..case.n {
            for (reach, costs) in [
                (
                    Reach {
                        nodes: by_hops[s].nodes,
                        sum: i128::from(by_hops[s].sum),
                        inverse_sum: by_hops[s].inverse_sum,
                        greatest: i128::from(by_hops[s].greatest),
                    },
                    &ones,
                ),
                (by_cost[s], &costs),
            ] {
                let best: Vec<i128> = best(&case, costs, s).into_iter().flatten().collect();
                assert_eq!(reach.nodes, best.len());
                assert_eq!(reach.sum, best.iter().sum::<i128>());
                assert_eq!(Some(&reach.greatest), best.iter().max());
                let inverse = best.iter().filter(|&&d| d != 0).map(|&d| 1.0 / d as f64);
                assert!((reach.inverse_sum - inverse.sum::<f64>()).abs() < 1e-9);
            }
        }
    }
}

/// Parts of a graph as sets of sets.
fn parts(parts: &[Vec<u32>]) -> BTreeSet<BTreeSet<u32>> {
    let sets = parts.iter().map(|p| p.iter().copied().collect());
    let sets: BTreeSet<BTreeSet<u32>> = sets.collect();
    assert_eq!(sets.len(), parts.len());
    assert_eq!(
        sets.iter().map(BTreeSet::len).sum::<usize>(),
        parts.iter().map(Vec::len).sum()
    );
    sets
}

#[test]
fn components_are_the_classes_of_reachability() {
    for (case, _) in cases(14, 120, 8) {
        let (g, rev) = (case.g(), case.rev());
        let classes = |reach: &[Vec<bool>]| -> BTreeSet<BTreeSet<u32>> {
            let class = |u: usize| (0..case.n).filter(move |&v| reach[u][v] && reach[v][u]);
            (0..case.n)
                .map(|u| class(u).map(|v| v as u32).collect())
                .collect()
        };
        let reach = case.reach();
        let leads = |a: &Vec<u32>, b: &Vec<u32>| reach[a[0] as usize][b[0] as usize];
        let strong = strongly_connected_components(g);
        let kosaraju = kosaraju_components(g, rev).unwrap();
        for found in [&strong, &kosaraju] {
            for (i, own) in found.iter().enumerate() {
                assert!(found[i + 1..].iter().all(|later| !leads(own, later)));
            }
        }
        assert_eq!(parts(&strong), classes(&reach));
        assert_eq!(parts(&kosaraju), classes(&reach));

        let mut both = case.edges.clone();
        both.extend(case.edges.iter().map(|&(u, v)| (v, u)));
        let joined = Case::new(case.n, true, both.into_iter().collect()).reach();
        let inc = case.directed.then_some(rev);
        let weak = connected_components(g, inc);
        assert_eq!(parts(&weak), classes(&joined));
        assert!(weak.iter().map(|p| p[0]).is_sorted());
        for part in &weak {
            assert_eq!(part.iter().min(), part.first());
            assert_eq!(
                parts(&[component_of(g, inc, part[0] as usize).unwrap()]),
                parts(std::slice::from_ref(part))
            );
        }
    }
}

#[test]
fn cuts_are_what_disconnects() {
    for (case, _) in cases(15, 200, 8).filter(|c| !c.0.directed) {
        let g = case.g();
        let count = |case: &Case| connected_components(case.g(), None).len();
        let whole = count(&case);
        // Without its edges a node is a component of its own, which it was not before if it had any.
        let cut = |v: u32| {
            let alone = g.of(v as usize).iter().all(|&w| w == v);
            count(&case.part(|a, b| a != v && b != v)) > whole + usize::from(!alone)
        };
        let found = articulation_points(g);
        assert_eq!(
            parts(&[found]),
            parts(&[(0..case.n as u32).filter(|&v| cut(v)).collect()])
        );
        let edges = undirected_edges(g).into_iter().map(|(u, v, _)| (u, v));
        let bridge =
            |&(u, v): &(u32, u32)| u != v && count(&case.part(|a, b| (a, b) != (u, v))) > whole;
        assert_eq!(bridges(g), edges.filter(bridge).collect::<Vec<_>>());

        // Every edge between two nodes is in one component, which no single node cuts, and two of them
        // have at most one node in common.
        let found = biconnected_component_edges(g);
        let edges = found.iter().flatten().filter(|e| e.0 != e.1);
        let edges: Vec<(u32, u32)> = edges.map(|&(u, v)| (u.min(v), u.max(v))).collect();
        assert!(
            case.edges
                .iter()
                .filter(|e| e.0 < e.1)
                .all(|e| edges.contains(e))
        );
        assert_eq!(edges.iter().collect::<BTreeSet<_>>().len(), edges.len());
        let nodes = |edges: &Vec<(u32, u32)>| edges.iter().flat_map(|e| [e.0, e.1]).collect();
        let nodes: Vec<BTreeSet<u32>> = found.iter().map(nodes).collect();
        for (i, own) in nodes.iter().enumerate() {
            assert!(
                nodes[..i]
                    .iter()
                    .all(|other| own.intersection(other).count() <= 1)
            );
            for &v in own {
                let rest =
                    case.part(|a, b| a != v && b != v && own.contains(&a) && own.contains(&b));
                assert_eq!(count(&rest), case.n - own.len() + 2);
            }
        }
    }
}

#[test]
fn topological_orders_and_longest_paths() {
    let mut sorted = 0;
    for (case, mut rng) in cases(16, 240, 7).filter(|c| c.0.directed) {
        // Every other graph has no cycles: its edges lead to greater numbers.
        let acyclic = rng.below(2) == 0;
        let case = case.part(|u, v| !acyclic || u < v);
        let (g, rev) = (case.g(), case.rev());
        // By definition: a node comes when all those before it are there, of several the one with the
        // lowest rank.
        let rank: Vec<u32> = (0..case.n).map(|_| rng.below(3) as u32).collect();
        let mut order: Vec<u32> = Vec::new();
        loop {
            let free = |v: &u32| {
                !order.contains(v) && rev.of(*v as usize).iter().all(|u| order.contains(u))
            };
            let next = (0..case.n as u32).filter(free);
            let Some(next) = next.min_by_key(|&v| (rank[v as usize], v)) else {
                break;
            };
            order.push(next);
        }
        let complete = order.len() == case.n;
        assert!(complete || !acyclic);
        let ranked = ranked_topological_sort(g, &rank).unwrap();
        assert_eq!((&ranked.items, ranked.complete), (&order, complete));
        let generations = topological_generations(g);
        assert_eq!(generations.complete, complete);
        let mut place = BTreeMap::new();
        for (i, generation) in generations.items.iter().enumerate() {
            place.extend(generation.iter().map(|&v| (v, i)));
        }
        assert_eq!(place.len(), order.len());
        for (&v, &own) in &place {
            let before = rev.of(v as usize).iter().map(|u| place[u] + 1).max();
            assert_eq!(own, before.unwrap_or(0));
        }
        sorted += usize::from(complete);
        let (out, inc) = case.costs(|_, _| rng.below(9) as i64 - 3);
        // An order can end before all nodes are in it. Then the path is the longest one between those that are.
        for order in [&order[..], &order[..order.len() / 2]] {
            let longest = longest_path(rev, &inc, order).unwrap().unwrap();
            let paths = (0..case.n).flat_map(|s| case.simple(s));
            let paths = paths.filter(|p| p.iter().all(|v| order.contains(v)));
            let most = paths.map(|p| cost_of(&case, &out, &p)).max();
            let own = (!longest.is_empty()).then(|| cost_of(&case, &out, &longest));
            assert_eq!(own, most);
        }
        let backwards: Vec<u32> = order.iter().rev().copied().collect();
        let wrong = longest_path(rev, &inc, &backwards).unwrap();
        let unled = |&v: &u32| rev.of(v as usize).is_empty();
        assert_eq!(wrong.is_some(), order.iter().all(unled));
    }
    assert!(sorted > 60, "{sorted}");
    let row = Case::new(2, true, vec![(0, 1)]);
    assert_eq!(costs_along(row.g(), &[1u64], &[1, 0]).unwrap(), None);
}

#[test]
fn the_period_is_the_greatest_divisor_of_all_cycles() {
    let mut periodic = 0;
    for (case, _) in cases(17, 300, 6) {
        if strongly_connected_components(case.g()).len() != 1 {
            continue;
        }
        let paths = (0..case.n).flat_map(|s| case.simple(s));
        let cycles = paths.filter(|p| case.edges.contains(&(end(p), p[0])));
        let divisor = cycles.map(|p| p.len() as u32).fold(0, gcd);
        assert_eq!(period(case.g()).unwrap(), divisor);
        periodic += usize::from(divisor > 1);
    }
    assert!(periodic > 10, "{periodic}");
}

#[test]
fn spanning_forests_matchings_and_sides() {
    for (case, mut rng) in cases(18, 200, 6) {
        let g = case.g();
        let sides = two_sides(g, case.directed.then(|| case.rev()));
        let possible = (0..1u32 << case.n).any(|set| {
            let joins = |&(u, v): &(u32, u32)| (set >> u) & 1 != (set >> v) & 1;
            case.edges.iter().all(joins)
        });
        assert_eq!(sides.is_some(), possible);
        if let Some(sides) = sides {
            let side: BTreeMap<u32, u8> = sides.iter().copied().collect();
            assert_eq!((side.len(), sides.len()), (case.n, case.n));
            assert!(case.edges.iter().all(|(u, v)| side[u] != side[v]));
        }
        if case.directed {
            continue;
        }
        let entries = undirected_edges(g);
        let edges: Vec<(u32, u32)> = entries.iter().map(|e| (e.0, e.1)).collect();
        assert!(
            edges
                .iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .eq(case.edges.iter().filter(|e| e.0 <= e.1))
        );
        let of_entries = case.costs(|_, _| rng.below(6) as i64 - 2).0;
        let costs: Vec<i64> = entries.iter().map(|e| of_entries[e.2]).collect();
        let components = connected_components(g, None).len();
        let size = case.n - components;
        let spans = |chosen: &[usize]| {
            let chosen = chosen.iter().map(|&i| edges[i]).collect();
            let part = Case::new(case.n, false, chosen);
            connected_components(part.g(), None).len() == components
        };
        let total = |chosen: &[usize]| chosen.iter().map(|&i| costs[i]).sum::<i64>();
        for maximum in [false, true] {
            let chosen = kruskal(case.n, &edges, &costs, maximum).unwrap();
            assert!(chosen.len() == size && spans(&chosen));
            assert!(chosen.is_sorted_by(|&a, &b| {
                let order = costs[a].cmp(&costs[b]);
                let order = if maximum { order.reverse() } else { order };
                order.then(a.cmp(&b)).is_lt()
            }));
            if edges.len() > 10 {
                continue;
            }
            let sets = (0..1usize << edges.len()).map(|set| {
                let has = |&i: &usize| set >> i & 1 != 0;
                (0..edges.len()).filter(has).collect::<Vec<_>>()
            });
            let forests = sets.filter(|set| set.len() == size && spans(set));
            let sums = forests.map(|set| total(&set));
            let best = if maximum { sums.max() } else { sums.min() };
            assert_eq!(best, Some(total(&chosen)));
        }
        let matching = maximal_matching(g);
        let ends: BTreeSet<u32> = matching.iter().flat_map(|e| [e.0, e.1]).collect();
        assert_eq!(ends.len(), 2 * matching.len());
        let covered = |e: &(u32, u32)| ends.contains(&e.0) || ends.contains(&e.1);
        assert!(edges.iter().all(|e| e.0 == e.1 || covered(e)));
        assert!(matching.iter().all(|e| edges.contains(e)));
    }
    assert!(has_negative(&[1i64, -1]) && !has_negative(&[0u64]) && !has_negative(&[-0.0]));
}

#[test]
fn votes_elect_the_nodes_that_spread_best() {
    let once = |_: usize| 1;
    let star = Case::new(5, false, vec![(0, 1), (0, 2), (0, 3), (1, 4)]);
    assert_eq!(voterank(star.g(), false, once, 5), [0, 1]);
    assert_eq!(voterank(star.g(), false, once, 1), [0]);
    // The end of a directed edge votes for its start. Once 3 is elected, 1 has nothing left for 2.
    let shared = Case::new(4, true, vec![(3, 0), (3, 1), (2, 1)]);
    assert_eq!(voterank(shared.g(), true, once, 4), [3]);
    let apart = Case::new(5, true, vec![(3, 0), (3, 1), (2, 4)]);
    assert_eq!(voterank(apart.g(), true, once, 5), [3, 2]);
    // Three parallel edges are three votes.
    let pairs = Case::new(5, false, vec![(0, 1), (0, 2), (3, 4)]);
    assert_eq!(voterank(pairs.g(), false, once, 1), [0]);
    let third = |k: usize| if (4..6).contains(&k) { 3 } else { 1 };
    assert_eq!(voterank(pairs.g(), false, third, 1), [3]);
    for n in 0..3 {
        assert!(voterank(Case::new(n, false, vec![]).g(), false, once, n).is_empty());
    }
    // Node 0 and node 3 have as many votes but for the rounding, which depends on the order of the edges. This
    // is what NetworkX 3.7 finds.
    let close = [
        (0, 5),
        (0, 1),
        (0, 3),
        (0, 4),
        (1, 3),
        (1, 4),
        (1, 7),
        (1, 6),
        (1, 2),
        (2, 6),
        (2, 7),
        (3, 4),
        (3, 6),
        (3, 7),
        (4, 6),
        (4, 7),
        (5, 7),
        (6, 7),
    ];
    let close = Case::new(8, false, close.to_vec());
    assert_eq!(voterank(close.g(), false, once, 8), [1, 7, 0, 6, 3]);
}

#[test]
fn cliques_are_the_maximal_ones() {
    for (case, mut rng) in cases(40, 200, 8).filter(|(case, _)| !case.directed) {
        let near = |u: usize, v: usize| u != v && case.edges.contains(&(u as u32, v as u32));
        let is_clique = |set: usize| {
            let own = (0..case.n).filter(move |v| set >> v & 1 == 1);
            own.clone()
                .all(|u| own.clone().all(|v| u == v || near(u, v)))
        };
        let sets = (1..1usize << case.n).filter(|&set| is_clique(set));
        let maximal =
            |set: &usize| (0..case.n).all(|v| set >> v & 1 == 1 || !is_clique(set | 1 << v));
        let expected: BTreeSet<usize> = sets.filter(maximal).collect();
        let search = CliqueSearch::new(case.g());
        let set = |clique: &Vec<usize>| clique.iter().fold(0, |set, v| set | 1 << v);
        let found: Vec<usize> = search.all().map(|clique| set(&clique)).collect();
        assert_eq!(found.len(), expected.len());
        assert_eq!(found.into_iter().collect::<BTreeSet<_>>(), expected);
        let (u, v) = (rng.below(case.n), rng.below(case.n));
        assert_eq!(search.with(&[u, v]).is_some(), near(u, v));
        let wanted = if near(u, v) { vec![u, v] } else { vec![u] };
        let found: Vec<_> = search.with(&wanted).unwrap().collect();
        assert!(found.iter().all(|clique| clique.starts_with(&wanted)));
        let has = |own: &&usize| *own & set(&wanted) == set(&wanted);
        assert_eq!(found.len(), expected.iter().filter(has).count());
        assert!(found.iter().all(|clique| expected.contains(&set(clique))));
    }
}

/// The cycle as it begins with its least node and, if it has no direction, goes on with the lesser neighbor.
fn canonical(cycle: &[u32], directed: bool) -> Vec<u32> {
    let least = (0..cycle.len()).min_by_key(|&i| cycle[i]).unwrap();
    let mut own = [&cycle[least..], &cycle[..least]].concat();
    if !directed && own[own.len() - 1] < own[1] {
        own[1..].reverse();
    }
    own
}

#[test]
fn simple_cycles_are_all_of_them_once() {
    for (case, _) in cases(41, 300, 6) {
        let least = if case.directed { 2 } else { 3 };
        let mut expected = BTreeSet::new();
        for path in (0..case.n).flat_map(|s| case.simple(s)) {
            if path.len() >= least && case.edges.contains(&(end(&path), path[0])) {
                expected.insert(canonical(&path, case.directed));
            }
        }
        for limit in [None, Some(0), Some(2), Some(3), Some(4), Some(5), Some(9)] {
            let found = SimpleCycles::new(case.g(), case.directed, limit).unwrap();
            let found: Vec<Vec<u32>> = found.map(|cycle| cycle.unwrap()).collect();
            let near = |cycle: &&Vec<u32>| limit.is_none_or(|limit| cycle.len() <= limit);
            let expected: BTreeSet<Vec<u32>> = expected.iter().filter(near).cloned().collect();
            assert_eq!(found.len(), expected.len());
            let own = found.iter().map(|cycle| canonical(cycle, case.directed));
            assert_eq!(own.collect::<BTreeSet<_>>(), expected);
        }
    }
}

/// The rank of some sets of edges under symmetric differences.
fn rank(sets: &[u64]) -> usize {
    let mut basis: Vec<u64> = Vec::new();
    for &set in sets {
        let rest = basis.iter().fold(set, |set, &own| set.min(set ^ own));
        if rest != 0 {
            basis.push(rest);
            basis.sort_unstable_by(|a, b| b.cmp(a));
        }
    }
    basis.len()
}

#[test]
fn a_cycle_basis_has_as_many_independent_cycles_as_there_are_edges_beside_a_forest() {
    for (case, mut rng) in cases(42, 200, 7).filter(|(case, _)| !case.directed) {
        let root = (rng.below(2) == 0).then(|| rng.below(case.n));
        let basis = cycle_basis(case.g(), root).unwrap();
        let edges: Vec<(u32, u32)> = case.edges.iter().copied().filter(|e| e.0 <= e.1).collect();
        let place = |u: u32, v: u32| {
            let edge = (u.min(v), u.max(v));
            edges.iter().position(|&own| own == edge).unwrap()
        };
        let sets: Vec<u64> = basis
            .iter()
            .map(|cycle| {
                let next = cycle.iter().skip(1).chain([&cycle[0]]);
                let own = cycle.iter().zip(next).map(|(&u, &v)| 1 << place(u, v));
                own.fold(0, |set: u64, edge: u64| {
                    assert_eq!(set & edge, 0);
                    set | edge
                })
            })
            .collect();
        let parts = connected_components(case.g(), None).len();
        assert_eq!(basis.len(), edges.len() + parts - case.n);
        assert_eq!(rank(&sets), basis.len());
    }
}

/// Numbers of the edges beside the lists of both directions.
fn numbers(case: &Case) -> (Vec<usize>, Vec<usize>) {
    let place = |u: u32, v: u32| {
        let edge = if case.directed || u <= v {
            (u, v)
        } else {
            (v, u)
        };
        case.edges.iter().position(|&own| own == edge).unwrap()
    };
    let mut out = Vec::new();
    let mut inc = Vec::new();
    for v in 0..case.n {
        out.extend(case.g().of(v).iter().map(|&w| place(v as u32, w)));
        inc.extend(case.rev().of(v).iter().map(|&u| place(u, v as u32)));
    }
    (out, inc)
}

#[test]
fn searches_along_edges_follow_each_one_once() {
    for (case, mut rng) in cases(43, 300, 7) {
        let (out, inc) = numbers(&case);
        for along in [Along::Out, Along::In, Along::Both] {
            if !case.directed && along != Along::Out {
                continue;
            }
            let g = EdgeLists {
                out: (case.g(), &out),
                inc: (case.rev(), &inc),
                along,
            };
            let start = rng.below(case.n) as u32;
            // The nodes that the search reaches, and the edges that it can follow from them.
            let step = |u: u32, v: u32| {
                (along != Along::In && case.edges.contains(&(u, v)))
                    || (along != Along::Out && case.edges.contains(&(v, u)))
            };
            let mut reached = vec![start];
            let mut i = 0;
            while i < reached.len() {
                let u = reached[i];
                let next = (0..case.n as u32).filter(|&v| step(u, v) && !reached.contains(&v));
                reached.extend(next.collect::<Vec<_>>());
                i += 1;
            }
            let mut expected = BTreeSet::new();
            for &u in &reached {
                let of = |(g, own): (Neighbors<'_>, &[usize])| own[g.entries(u as usize)].to_vec();
                if along != Along::In {
                    expected.extend(of(g.out));
                }
                if along != Along::Out {
                    expected.extend(of(g.inc));
                }
            }
            for found in [edge_dfs(g, &[start]), edge_bfs(g, &[start])] {
                let found = found.unwrap();
                assert_eq!(found.len(), expected.len());
                let own: BTreeSet<usize> = found.iter().map(|edge| edge.2).collect();
                assert_eq!(own, expected);
                let mut known = vec![start];
                for &(u, v, number, against) in &found {
                    let edge = if against { (v, u) } else { (u, v) };
                    assert!(known.contains(&u) && case.edges.contains(&edge));
                    let (a, b) = *case.edges.iter().nth(number).unwrap();
                    assert!(edge == (a, b) || (!case.directed && edge == (b, a)));
                    known.push(v);
                }
            }
            // There is a cycle unless the edges make a forest or, followed in one direction, lead on for good.
            let nodes: Vec<u32> = (0..case.n as u32).collect();
            let cyclic = if case.directed && along != Along::Both {
                !topological_generations(case.g()).complete
            } else {
                let parts = connected_components(case.g(), Some(case.rev())).len();
                case.edges
                    .iter()
                    .filter(|e| case.directed || e.0 <= e.1)
                    .count()
                    + parts
                    > case.n
            };
            let cycle = find_cycle(g, &nodes).unwrap();
            assert_eq!(cycle.is_some(), cyclic);
            let Some(cycle) = cycle else {
                continue;
            };
            let next = cycle.iter().skip(1).chain([&cycle[0]]);
            assert!(cycle.iter().zip(next).all(|(a, b)| a.1 == b.0));
            let distinct = |of: fn(&Followed) -> usize| {
                let own: BTreeSet<usize> = cycle.iter().map(of).collect();
                own.len() == cycle.len()
            };
            assert!(distinct(|edge| edge.0 as usize) && distinct(|edge| edge.2));
        }
    }
}

#[test]
fn euler_walks_come_along_every_edge_once() {
    let mut walks = 0;
    for (case, mut rng) in cases(44, 600, 6) {
        // The graph without edges of a random walk's complement: all degrees fit by construction.
        let mut at = rng.below(case.n) as u32;
        let start = at;
        let mut left = case.edges.clone();
        let mut walked = Vec::new();
        while let Some(&(u, v)) = left.iter().find(|e| e.0 == at) {
            left.remove(&(u, v));
            if !case.directed {
                left.remove(&(v, u));
            }
            walked.push((u, v));
            at = v;
        }
        let own = Case::new(case.n, case.directed, walked.clone());
        let (out, _) = numbers(&own);
        let steps = euler_walk(own.g(), &out, start as usize).unwrap();
        assert_eq!(steps.len(), walked.len());
        let used: BTreeSet<usize> = steps.iter().map(|step| step.2).collect();
        assert_eq!(used.len(), walked.len());
        assert!(steps.iter().all(|&(v, u, _)| own.edges.contains(&(u, v))));
        assert!(steps.windows(2).all(|pair| pair[0].1 == pair[1].0));
        assert!(steps.last().is_none_or(|step| step.1 == start));
        walks += usize::from(steps.len() > 3);
    }
    assert!(walks > 100);
    let two = Case::new(2, true, vec![(0, 1)]);
    let invalid = |r: Result<()>| assert!(matches!(r, Err(Error::InvalidArgument(_))));
    invalid(euler_walk(two.g(), &[1], 0).map(drop));
    invalid(euler_walk(two.g(), &[0], 2).map(drop));
}

#[test]
fn topological_sorts_are_all_orders_that_no_edge_leads_back_in() {
    let mut several = 0;
    let directed = cases(45, 200, 5).filter(|(case, _)| case.directed);
    let both = directed.flat_map(|(case, _)| [case.part(|u, v| u < v), case]);
    for case in both {
        let mut orders: Vec<Vec<u32>> = vec![vec![]];
        for _ in 0..case.n {
            let longer = orders.iter().flat_map(|order| {
                let next = (0..case.n as u32).filter(|v| !order.contains(v));
                let next = next.filter(|&v| {
                    let mut before = case.edges.iter().filter(|e| e.1 == v);
                    before.all(|e| order.contains(&e.0))
                });
                next.map(|v| [order.as_slice(), &[v]].concat())
                    .collect::<Vec<_>>()
            });
            orders = longer.collect();
        }
        let mut sorts = TopologicalSorts::new(case.g());
        let mut found = BTreeSet::new();
        let mut complete = true;
        while let Some(sort) = sorts.next(case.g()) {
            complete &= sort.complete;
            assert!(!complete || found.insert(sort.items));
        }
        assert_eq!(complete, topological_generations(case.g()).complete);
        assert_eq!(found, orders.into_iter().collect());
        several += usize::from(found.len() > 3);
    }
    assert!(several > 30);
}

#[test]
fn reweighing_keeps_the_shortest_paths() {
    for (case, mut rng) in cases(46, 200, 6).filter(|(case, _)| case.directed) {
        let (costs, _) = case.costs(|_, _| rng.below(8) as i64 - 2);
        let every: Vec<u32> = (0..case.n as u32).collect();
        let all = bellman_ford(case.g(), &costs, &every, true).unwrap();
        if all.negative_cycle.is_some() {
            continue;
        }
        let other = reweigh(case.g(), &costs, &all.distances).unwrap();
        assert!(!has_negative(&other));
        for s in 0..case.n {
            let (own, others) = (best(&case, &costs, s), best(&case, &other, s));
            for path in case.simple(s) {
                let t = end(&path) as usize;
                let is_best = Some(cost_of(&case, &costs, &path)) == own[t];
                assert_eq!(Some(cost_of(&case, &other, &path)) == others[t], is_best);
            }
        }
    }
}

#[test]
fn a_version_of_lists_has_their_edges() {
    for (case, mut rng) in cases(47, 60, 12) {
        let (weights, _) = case.costs(|_, _| rng.below(5) as u64);
        for weights in [None, Some(&weights[..])] {
            let version = to_snapshot(case.g(), case.directed, weights).unwrap();
            assert_eq!(version.is_directed(), case.directed);
            let ids = version.nodes();
            assert_eq!(ids.len(), case.n);
            assert!(ids.iter().enumerate().all(|(i, id)| id.parse() == Ok(i)));
            let mut count = 0;
            for u in 0..case.n {
                for (&v, k) in case.g().of(u).iter().zip(case.g().entries(u)) {
                    let weight = version.weight(&ids[u], &ids[v as usize]);
                    assert_eq!(weight.unwrap(), weights.map_or(1, |weights| weights[k]));
                    count += usize::from(case.directed || u <= v as usize);
                }
            }
            assert_eq!(version.edge_count(), count);
        }
    }
}

/// A matrix times a vector, and what is left when both sides of an equation should be the same.
fn times(case: &Case, weights: &[f64], x: &[f64]) -> Vec<f64> {
    let mut y = vec![0.0; case.n];
    for u in 0..case.n {
        for (&v, k) in case.g().of(u).iter().zip(case.g().entries(u)) {
            y[v as usize] += x[u] * weights[k];
        }
    }
    y
}

#[test]
fn power_iterations_end_at_a_fixed_point() {
    let rounds = Rounds {
        most: 20_000,
        change: 1e-12,
    };
    let close = |a: &[f64], b: &[f64]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-8);
    let mut settled = 0;
    for (case, mut rng) in cases(48, 120, 7) {
        let n = case.n;
        let (weights, _) = case.costs(|_, _| 1.0 + rng.below(3) as f64);
        let weight = |k: usize| weights[k];
        let even = vec![1.0 / n as f64; n];
        let jump: Vec<f64> = (0..n).map(|v| (v + 1) as f64).collect();
        let sum: f64 = jump.iter().sum();
        let jump: Vec<f64> = jump.iter().map(|x| x / sum).collect();
        let surfer = Surfer {
            alpha: 0.85,
            start: &even,
            jump: &jump,
            dangling: &even,
        };
        let ranks = pagerank(case.g(), weight, surfer, rounds).unwrap().unwrap();
        // Who is at a node follows an edge by its share of the weights, or jumps from a node without one.
        let mut expected: Vec<f64> = jump.iter().map(|x| 0.15 * x).collect();
        for u in 0..n {
            let own = case.g().entries(u);
            let strength: f64 = weights[own.clone()].iter().sum();
            for (&v, k) in case.g().of(u).iter().zip(own) {
                expected[v as usize] += 0.85 * ranks[u] * weights[k] / strength;
            }
            if strength == 0.0 {
                (0..n).for_each(|v| expected[v] += 0.85 * ranks[u] * even[v]);
            }
        }
        assert!(close(&ranks, &expected));
        assert!((ranks.iter().sum::<f64>() - 1.0).abs() < 1e-9);

        let base: Vec<f64> = (0..n).map(|v| v as f64 / 2.0).collect();
        let katz = katz_centrality(case.g(), weight, 0.01, &base, &even, rounds);
        let katz = katz.unwrap().unwrap();
        let next = times(&case, &weights, &katz).into_iter().zip(&base);
        assert!(close(
            &katz,
            &next.map(|(x, b)| 0.01 * x + b).collect::<Vec<_>>()
        ));

        // (A graph without cycles has no positive one.)
        let start: Vec<f64> = (0..n).map(|v| 1.0 + v as f64).collect();
        let found = eigenvector_centrality(case.g(), weight, &start, rounds).unwrap();
        if let Some(own) = found.filter(|_| !case.directed && !case.edges.is_empty()) {
            let next = times(&case, &weights, &own);
            let ratio = next.iter().sum::<f64>() / own.iter().sum::<f64>();
            assert!(close(
                &next,
                &own.iter().map(|x| x * ratio).collect::<Vec<_>>()
            ));
            assert!((own.iter().map(|x| x * x).sum::<f64>() - 1.0).abs() < 1e-8);
            settled += 1;
        }
        let found = hubs_and_authorities(case.g(), weight, &even, rounds).unwrap();
        if let Some((hubs, authorities)) = found.filter(|_| !case.edges.is_empty()) {
            let next = times(&case, &weights, &hubs);
            assert!(close(&authorities, &next));
            assert!((hubs.iter().fold(0.0f64, |a, &b| a.max(b)) - 1.0).abs() < 1e-9);
            settled += 1;
        }
        let few = Rounds {
            most: 0,
            change: 1e-12,
        };
        assert_eq!(pagerank(case.g(), weight, surfer, few).unwrap(), None);
    }
    assert!(settled > 60);
}

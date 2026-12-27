//! Fresh queries against standing-query updates (`cargo run --release -p chronograph-core
//! --example standing_queries [-- --quick]`).
//!
//! Queries on a generated directed graph (`n` nodes, about `5 n` arcs, half of them to a nearby
//! node so that triangles are common; labels `A` and `B` on a fifth of the nodes each): directed
//! triangles, two-hop paths counted per start node, a label-filtered two-hop pattern, and one or
//! two for each of `OPTIONAL MATCH`, `UNWIND`, `WITH`, `UNION` and variable-length relationships.
//! For batches of 1, 10 and 100 random edits (arc insertions and deletions, and label
//! changes), each over 5 scenarios (3 with `--quick`; sibling branches of one base version), it
//! times `StandingQuery::at` from the base (dynamic policy), `changes` from the base to the
//! result, and a fresh `query` on the target twice: first on the new version (which builds its
//! dense adjacency, as the first query on a version does) and then again (adjacency cached).
//! Results are checked to be equal outside the timed sections. Medians over the scenarios;
//! ratios are fresh time divided by update time.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use chronograph_core::query::{StandingOptions, StandingQuery};
use chronograph_core::{Graph, Snapshot, UpdateMode, UpdatePolicy, query};

/// SplitMix64: deterministic and identical on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn name(i: usize) -> String {
    format!("v{i:06}")
}

/// A random arc: to a node at most 8 positions away (either way) half of the time, anywhere
/// otherwise.
fn arc(rng: &mut Rng, n: usize) -> (usize, usize) {
    let i = rng.below(n);
    let j = if rng.below(2) == 0 {
        (i + n + 1 + rng.below(8) - 9 * rng.below(2)) % n
    } else {
        rng.below(n)
    };
    (i, j)
}

fn graph(n: usize, seed: u64) -> Snapshot {
    let mut rng = Rng(seed);
    let mut g = Graph::directed();
    g.add_nodes((0..n).map(name)).unwrap();
    for i in 0..n {
        match rng.below(5) {
            0 => g.set_node_attr(&name(i), "label", "A").unwrap(),
            1 => g.set_node_attr(&name(i), "label", "B").unwrap(),
            _ => {}
        }
    }
    let mut arcs = 0;
    while arcs < 5 * n {
        let (i, j) = arc(&mut rng, n);
        if i != j
            && g.add_edge(&name(i), &name(j), 1 + rng.below(9) as u64)
                .is_ok()
        {
            arcs += 1;
        }
    }
    g.commit("base")
}

/// A batch of `size` edits: arc insertions (45%), arc deletions (45%), label changes (10%).
fn batch(base: &Snapshot, size: usize, rng: &mut Rng) -> Snapshot {
    let mut g = base.branch();
    let n = base.node_count();
    let edges = base.edges();
    let mut done = 0;
    while done < size {
        let ok = match rng.below(20) {
            0..=8 => {
                let (i, j) = arc(rng, n);
                i != j
                    && g.add_edge(&name(i), &name(j), 1 + rng.below(9) as u64)
                        .is_ok()
            }
            9..=17 => {
                let (u, v, _) = &edges[rng.below(edges.len())];
                g.remove_edge(u, v).is_ok()
            }
            _ => {
                let label = ["A", "B", "C"][rng.below(3)];
                g.set_node_attr(&name(rng.below(n)), "label", label).is_ok()
            }
        };
        done += usize::from(ok);
    }
    g.commit("batch")
}

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort();
    (xs[(xs.len() - 1) / 2] + xs[xs.len() / 2]) / 2
}

fn median_u64(mut xs: Vec<u64>) -> u64 {
    xs.sort_unstable();
    (xs[(xs.len() - 1) / 2] + xs[xs.len() / 2]) / 2
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

fn run(label: &str, text: &str, base: &Snapshot, scenarios: usize) {
    let params = BTreeMap::new();
    let options = StandingOptions::new().with_policy(UpdatePolicy::Dynamic);
    let mut builds = Vec::new();
    let mut sq = None;
    for _ in 0..3 {
        let t = Instant::now();
        let s = StandingQuery::build_with(base, text, &params, options).unwrap();
        builds.push(t.elapsed());
        sq = Some(s);
    }
    let sq = sq.unwrap();
    let t = Instant::now();
    let warm = query(base, text, &params).unwrap();
    let fresh_base = t.elapsed();
    assert_eq!(sq.result(), warm);
    println!(
        "{label}: {} rows; standing build {:.1} ms (median of 3), work {}; fresh query {:.1} ms",
        sq.row_count(),
        ms(median(builds)),
        sq.stats().work,
        ms(fresh_base)
    );
    println!(
        "  {:>5} {:>10} {:>10} {:>10} {:>9} {:>11} {:>11} {:>8} {:>8} {:>8} {:>7}",
        "batch",
        "update ms",
        "changes ms",
        "cold ms",
        "warm ms",
        "cold/update",
        "warm/update",
        "seeds",
        "delta",
        "changed",
        "work"
    );
    let mut rng = Rng(0x57A_D1E6);
    for size in [1usize, 10, 100] {
        let (mut update, mut feed, mut cold, mut warm) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut seeds, mut delta, mut changed, mut work) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut incremental = 0;
        for _ in 0..scenarios {
            let target = batch(base, size, &mut rng);
            let t = Instant::now();
            let moved = sq.at(&target).unwrap();
            update.push(t.elapsed());
            let t = Instant::now();
            let changes = sq.changes(&moved).unwrap();
            feed.push(t.elapsed());
            let t = Instant::now();
            let first = query(&target, text, &params).unwrap();
            cold.push(t.elapsed());
            let t = Instant::now();
            let second = query(&target, text, &params).unwrap();
            warm.push(t.elapsed());
            assert_eq!(first, second);
            assert_eq!(moved.result(), first);
            let s = moved.stats();
            incremental += usize::from(moved.mode() == UpdateMode::Incremental);
            seeds.push(s.seeds);
            delta.push(s.delta_rows);
            changed.push((changes.added.len() + changes.removed.len()) as u64);
            work.push(s.work);
        }
        let (u, c, w) = (median(update), median(cold), median(warm));
        println!(
            "  {:>5} {:>10.3} {:>10.3} {:>10.2} {:>9.2} {:>11.0} {:>11.0} {:>8} {:>8} {:>8} {:>7}{}",
            size,
            ms(u),
            ms(median(feed)),
            ms(c),
            ms(w),
            c.as_secs_f64() / u.as_secs_f64(),
            w.as_secs_f64() / u.as_secs_f64(),
            median_u64(seeds),
            median_u64(delta),
            median_u64(changed),
            median_u64(work),
            if incremental == scenarios {
                String::new()
            } else {
                format!(" ({} of {scenarios} rebuilt)", scenarios - incremental)
            }
        );
    }
}

fn main() {
    let quick = std::env::args().any(|a| a == "--quick");
    let scenarios = if quick { 3 } else { 5 };
    let n = if quick { 2_000 } else { 20_000 };
    let base = graph(n, 1);
    println!(
        "graph: {} nodes, {} arcs{}",
        base.node_count(),
        base.edge_count(),
        if quick { " (--quick)" } else { "" }
    );
    run(
        "triangles",
        "MATCH (a)-->(b)-->(c)-->(a) RETURN a, b, c",
        &base,
        scenarios,
    );
    run(
        "two-hop paths per node",
        "MATCH (a)-->(b)-->(c) WHERE a <> c RETURN a, count(*) AS paths",
        &base,
        scenarios,
    );
    run(
        "label-filtered two-hop",
        "MATCH (a:A)-[r]->(b:B)-[s]->(c:A) RETURN a, b, c, weight(r) + weight(s) AS w",
        &base,
        scenarios,
    );
    run(
        "optional neighbors",
        "MATCH (a:A) OPTIONAL MATCH (a)-[r]->(b:B) WHERE weight(r) > 5 RETURN a, b",
        &base,
        scenarios,
    );
    run(
        "neighbors by weight",
        "MATCH (a:A) UNWIND [1, 5, 9] AS w MATCH (a)-[r]->(b) WHERE weight(r) = w RETURN a, w, b",
        &base,
        scenarios,
    );
    run(
        "from filtered groups",
        "MATCH (a:A)-->(b) WITH b, count(*) AS n WHERE n > 2 MATCH (b)-->(c:B) RETURN b, n, c",
        &base,
        scenarios,
    );
    run(
        "from the 100 most popular",
        "MATCH ()-->(b) WITH b, count(*) AS n ORDER BY n DESC, b LIMIT 100 \
         MATCH (b)-->(c) RETURN b, n, collect(c) AS cs",
        &base,
        scenarios,
    );
    run(
        "either way",
        "MATCH (a:A)-->(b:B) RETURN a, b UNION MATCH (a:A)<--(b:B) RETURN a, b",
        &base,
        scenarios,
    );
    run(
        "reach in two or three hops",
        "MATCH (a:A)-[*2..3]->(b:B) RETURN a, count(DISTINCT b) AS reach",
        &base,
        scenarios,
    );
}

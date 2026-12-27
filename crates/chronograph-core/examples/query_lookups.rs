//! Lookups by ID, label and property in queries and statements (`cargo run --release -p
//! chronograph-core --example query_lookups [-- --quick | --large]`).
//!
//! The graph: `n` nodes and `5 n` distinct random arcs with weights 1 to 9; every node has a
//! `label` (`A`, `B` or `C`, one in 1,000 `Rare` instead), `x` (0 to 99), a unique integer `k` and
//! a unique string `mail`; every arc has a `type` (`R` or `S`). It times
//!
//! * queries on one version (*warm*: the median of repeated runs, after the first two),
//! * the same queries as the first one on a new version (*next version*: each version is one edit
//!   after the one before, and the versions before it were queried too),
//! * the first query of a new lineage, which builds the index that it uses,
//! * statements, each on a new branch of the graph, and
//! * 1,000 statements in a row on one workspace.
//!
//! It uses only the public interface, so that the same source measures any version of the library.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use chronograph_core::{Graph, Snapshot, Value, execute, query};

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
    format!("v{i:07}")
}

fn mail(i: usize) -> String {
    format!("user{i}@example.org")
}

fn graph(n: usize) -> Snapshot {
    let mut rng = Rng(7);
    let mut g = Graph::directed();
    g.add_nodes((0..n).map(name)).unwrap();
    let mut attrs = Vec::new();
    for i in 0..n {
        let label = match rng.below(3_000) {
            0..3 => "Rare",
            l => ["A", "B", "C"][l % 3],
        };
        attrs.push((name(i), "label", Value::from(label)));
        attrs.push((name(i), "x", Value::Int(rng.below(100) as i64)));
        attrs.push((name(i), "k", Value::Int(i as i64)));
        attrs.push((name(i), "mail", Value::from(mail(i))));
    }
    g.set_node_attrs(attrs).unwrap();
    let mut arcs = std::collections::BTreeSet::new();
    while arcs.len() < 5 * n {
        arcs.insert((rng.below(n), rng.below(n)));
    }
    let arcs: Vec<(String, String)> = arcs.into_iter().map(|(u, v)| (name(u), name(v))).collect();
    g.add_edges(
        arcs.iter()
            .map(|(u, v)| (u.clone(), v.clone(), 1 + rng.below(9) as u64)),
    )
    .unwrap();
    g.set_edge_attrs(
        arcs.into_iter()
            .map(|(u, v)| (u, v, "type", Value::from(["R", "S"][rng.below(2)]))),
    )
    .unwrap();
    g.commit("base")
}

type Params = BTreeMap<String, Value>;

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort();
    (xs[(xs.len() - 1) / 2] + xs[xs.len() / 2]) / 2
}

/// A duration in microseconds, with as many digits as it has meaning.
fn us(d: Duration) -> String {
    let x = d.as_secs_f64() * 1e6;
    if x < 100.0 {
        format!("{x:.1}")
    } else {
        format!("{x:.0}")
    }
}

/// The time of `f`: the median over batches of about 10 ms.
fn warm(mut f: impl FnMut()) -> Duration {
    f();
    f();
    let mut batches = Vec::new();
    for _ in 0..7 {
        let start = Instant::now();
        let mut runs = 0u32;
        while runs == 0 || start.elapsed() < Duration::from_millis(10) {
            f();
            runs += 1;
        }
        batches.push(start.elapsed() / runs);
    }
    median(batches)
}

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    let n = match arg.as_str() {
        "--quick" => 2_000,
        "--large" => 200_000,
        _ => 20_000,
    };
    let base = graph(n);
    println!(
        "graph: {} nodes, {} arcs",
        base.node_count(),
        base.edge_count()
    );
    let mut rng = Rng(11);
    let mut mails = |count: usize| -> Value {
        Value::from(
            (0..count)
                .map(|_| Value::from(mail(rng.below(n))))
                .collect::<Vec<_>>(),
        )
    };
    let params: Params = BTreeMap::from([
        ("id".to_string(), Value::from(name(n / 3))),
        ("mail".to_string(), Value::from(mail(n / 2))),
        ("mails".to_string(), mails(10)),
        ("lo".to_string(), Value::Int(n as i64 / 2)),
        ("hi".to_string(), Value::Int(n as i64 / 2 + 100)),
    ]);

    println!("\nqueries (µs)");
    println!("{:>10} {:>12} {:>9}  query", "warm", "next version", "rows");
    let queries = [
        "MATCH (n) WHERE id(n) = $id RETURN n.x",
        "MATCH (n {mail: $mail}) RETURN n",
        "MATCH (n) WHERE n.mail IN $mails RETURN n",
        "MATCH (n) WHERE n.k >= $lo AND n.k < $hi RETURN count(*)",
        "MATCH (n) WHERE n.mail STARTS WITH 'user77' RETURN count(*)",
        "MATCH (n:Rare) RETURN n",
        "MATCH (n:A {x: 7}) RETURN count(*)",
        "MATCH (a {mail: $mail})-->(b)-->(c) RETURN count(*)",
        "MATCH (a)-[:R]->(b {mail: $mail}) RETURN a",
        "MATCH (a:A)-->(b:B)-->(c {mail: $mail}) RETURN a, b",
        "MATCH (a {mail: $mail})-[*1..3]->(b) RETURN count(DISTINCT b)",
        // Nothing to look up, or most of the graph.
        "MATCH (n) RETURN count(*)",
        "MATCH (n:A) WHERE n.x > 50 RETURN count(*)",
        "MATCH (n:A) RETURN n LIMIT 1",
        "MATCH (n) WHERE n.x >= 0 RETURN n LIMIT 1",
        "MATCH (a)-[r]->(b) RETURN a, b LIMIT 10",
        "MATCH (a:A)-[r:R]->(b:B) WHERE weight(r) < 5 RETURN count(*)",
        "MATCH (a:B)-->(b) RETURN DISTINCT b.x AS x ORDER BY x",
        "MATCH (a)-[r]->(b) RETURN a, b, weight(r) AS w ORDER BY w DESC, a, b LIMIT 100",
        "MATCH (a)-->(b)-->(c)-->(a) RETURN count(*)",
        "MATCH (a)--(b) WHERE id(a) < id(b) RETURN count(*)",
    ];
    for text in queries {
        let ask = |s: &Snapshot| {
            let r = query(s, text, &params).unwrap();
            if r.columns == ["count(*)"] || r.columns == ["count(DISTINCT b)"] {
                r.value_or_rows()
            } else {
                r.rows.len() as i64
            }
        };
        let rows = ask(&base);
        let t = warm(|| {
            ask(&base);
        });
        // The first query on each of a line of versions, one edit apart.
        let mut g = base.branch();
        let mut firsts = Vec::new();
        for i in 0..5 {
            g.set_node_attr(&name(17 * i + 5), "x", 1 + i as i64)
                .unwrap();
            let s = g.commit("");
            let start = Instant::now();
            ask(&s);
            firsts.push(start.elapsed());
        }
        println!("{:>10} {:>12} {rows:>9}  {text}", us(t), us(median(firsts)));
    }

    println!("\nthe first query of a new lineage (µs)");
    for text in [
        "MATCH (n) WHERE id(n) = $id RETURN n.x",
        "MATCH (n {k: $lo}) RETURN n",
        "MATCH (n {mail: $mail}) RETURN n",
        "MATCH (n:Rare) RETURN n",
    ] {
        let mut times = Vec::new();
        for _ in 0..3 {
            let s = graph(n);
            let start = Instant::now();
            query(&s, text, &params).unwrap();
            times.push(start.elapsed());
        }
        println!("{:>10}  {text}", us(median(times)));
    }

    println!("\nstatements, each on a new branch (µs)");
    println!("{:>10}  statement", "time");
    for text in [
        "MATCH (n) WHERE id(n) = $id SET n.x = 1",
        "MATCH (n {mail: $mail}) SET n.x = 1",
        "MERGE (n:A {mail: $mail}) ON MATCH SET n.seen = true",
        "UNWIND range(0, 999) AS i MERGE (n:M {k: i % 100})",
        "UNWIND range(0, 999) AS i MERGE (n:N {key: i})",
        "UNWIND range(0, 999) AS i MATCH (a {k: i}), (b {k: i + 1}) CREATE (a)-[:NEXT]->(c)-[:NEXT]->(b)",
        "MATCH (n:Rare) SET n.x = 1",
        // Most of the graph.
        "MATCH (a)-[r:R]->(b) WHERE weight(r) = 1 SET r.weight = 2",
        "MATCH (n:A) WHERE n.x < 10 DETACH DELETE n",
        "UNWIND range(1, 10000) AS i CREATE (:N {i: i})",
    ] {
        let mut times = Vec::new();
        for _ in 0..7 {
            let mut g = base.branch();
            let start = Instant::now();
            execute(&mut g, text, &params).unwrap();
            times.push(start.elapsed());
        }
        println!("{:>10}  {text}", us(median(times)));
    }

    println!("\n1,000 statements in a row on one workspace (ms in total)");
    for text in [
        "MERGE (n:N {key: $i}) ON CREATE SET n.v = 1 ON MATCH SET n.v = n.v + 1",
        "MATCH (a {k: $i}) SET a.x = 1",
        "MATCH (a) WHERE id(a) = $id CREATE (a)-[:LOG]->(:Entry {i: $i})",
    ] {
        let mut g = base.branch();
        let start = Instant::now();
        for i in 0..1_000 {
            let mut p = params.clone();
            p.insert("i".into(), Value::Int(i % 500));
            execute(&mut g, text, &p).unwrap();
        }
        println!("{:>10.1}  {text}", start.elapsed().as_secs_f64() * 1e3);
    }
}

trait Count {
    fn value_or_rows(&self) -> i64;
}

impl Count for chronograph_core::QueryResult {
    /// The number a counting query returned.
    fn value_or_rows(&self) -> i64 {
        match self.rows[0][0] {
            Value::Int(n) => n,
            _ => self.rows.len() as i64,
        }
    }
}

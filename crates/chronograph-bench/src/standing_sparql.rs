//! Matched standing SPARQL and warm ordinary queries. Keep the base and target snapshots
//! live on both sides of each heap measurement. Materialize and check every result outside
//! the timer; alternate the order of the timed calls.

use std::fmt::Write;
use std::hint::black_box;
use std::time::Instant;

use chronograph_core::rdf::{self, Format};
use chronograph_core::sparql::{self, Query, QueryOptions, StandingQuery};
use chronograph_core::{Snapshot, UpdatePolicy};
use serde_json::{Value, json};

use crate::{median, memory};

const QUERIES: &[(&str, &str)] = &[
    (
        "chain",
        "SELECT ?s ?z { ?s <urn:group> <urn:g0> ; <urn:p> ?x . ?x <urn:p> ?z }",
    ),
    (
        "triangle",
        "SELECT (COUNT(*) AS ?n) { ?s <urn:p> ?x . ?x <urn:p> ?y . ?s <urn:q> ?y }",
    ),
    (
        "group",
        "SELECT ?g (COUNT(*) AS ?n) { ?s <urn:p> ?x ; <urn:group> ?g } GROUP BY ?g",
    ),
    (
        "optional",
        "SELECT ?s ?v { ?s <urn:p> ?x OPTIONAL { ?x <urn:value> ?v FILTER(?v > 40) } }",
    ),
    (
        "not_exists",
        "SELECT ?s { ?s <urn:value> ?v FILTER NOT EXISTS { ?s <urn:p> ?x } }",
    ),
    (
        "gate",
        "SELECT ?x { <urn:n0> <urn:p> ?pivot . ?x <urn:q> ?y }",
    ),
];

fn dataset(n: usize) -> Snapshot {
    let mut data = String::new();
    for i in 0..n {
        let (one, two) = ((i + 1) % n, (i + 2) % n);
        let (g, v) = (i % 1000, i % 100);
        writeln!(
            data,
            "<urn:n{i}> <urn:p> <urn:n{one}> ; <urn:q> <urn:n{two}> ; \
            <urn:group> <urn:g{g}> ; <urn:value> {v} ; <urn:tag> \"item {i}\" ."
        )
        .unwrap();
    }
    let base = rdf::parse(&data, Format::Turtle, &Default::default(), "ring").unwrap();
    assert_eq!(base.parallel_edge_count().unwrap(), 5 * n);
    base
}

fn edit(base: &Snapshot, n: usize, count: usize) -> Snapshot {
    let mut g = base.branch();
    for j in 0..count {
        let i = (j * 7919) % n;
        let s = format!("urn:n{i}");
        if j % 2 == 0 {
            g.remove_parallel_edge(&s, &format!("urn:n{}", (i + 1) % n), "urn:p")
                .unwrap();
        } else {
            let o = format!("urn:n{}", (i + 3) % n);
            g.add_parallel_edge(
                &s,
                &o,
                Some("urn:p"),
                1,
                [] as [(&str, chronograph_core::Value); 0],
            )
            .unwrap();
        }
    }
    g.commit("edits")
}

fn measure(base: &Snapshot, name: &str, text: &str, n: usize, reps: usize) -> Value {
    let options = QueryOptions::default();
    let initial = memory::live();
    let t = Instant::now();
    let q = StandingQuery::build_with(base, text, &options, UpdatePolicy::Dynamic).unwrap();
    let build_seconds = t.elapsed().as_secs_f64();
    let build_bytes = memory::live() - initial;
    assert!(q.is_maintained(), "{name}");
    let parsed = Query::parse(text, None).unwrap();
    assert_eq!(q.result(), parsed.run(base, &options).unwrap());
    let mut samples = Vec::new();
    for count in [1, 10, 1000] {
        let target = edit(base, n, count);
        let (reference, scans) = parsed.run_with_stats(&target, &options).unwrap();
        let before = memory::live();
        let warm = q.at(&target).unwrap();
        let retained = memory::live() - before;
        assert_eq!(warm.result(), reference, "{name}, {count} edits");
        let mut incremental = Vec::new();
        let mut full = Vec::new();
        let mut read = Vec::new();
        for rep in 0..reps {
            for moving in [rep % 2 == 0, rep % 2 != 0] {
                if moving {
                    let t = Instant::now();
                    let next = black_box(q.at(&target).unwrap());
                    incremental.push(t.elapsed().as_secs_f64());
                    assert_eq!(warm.stats(), next.stats());
                    let t = Instant::now();
                    let result = black_box(next.result());
                    read.push(t.elapsed().as_secs_f64());
                    assert_eq!(reference, result, "{name}, {count} edits");
                } else {
                    let t = Instant::now();
                    let result = black_box(sparql::query(&target, text, &options).unwrap());
                    full.push(t.elapsed().as_secs_f64());
                    assert_eq!(reference, result);
                }
            }
        }
        let stats = warm.stats();
        samples.push(json!({
            "edits":count, "rows":warm.row_count(), "mode":warm.mode().as_str(), "reason":stats.reason,
            "changed":stats.changed_triples, "added":stats.added_rows, "removed":stats.removed_rows,
            "at_triples":stats.scanned_triples,"fresh_triples":scans.scanned_triples,
            "at_pairs":stats.compared_rows,"fresh_pairs":scans.compared_rows,
            "work":stats.work,"blocks":stats.copied_blocks,"retained_bytes":retained,
            "at_s":median(incremental.clone()),"query_s":median(full.clone()),"read_s":median(read.clone()),
            "at_samples_s":incremental,"query_samples_s":full,"read_samples_s":read,
        }));
    }
    json!({"name":name,"text":text,"build_s":build_seconds,"build_bytes":build_bytes,
        "build_work":q.stats().work,"samples":samples})
}

pub fn main(args: Vec<String>) -> Result<(Value, Option<String>), String> {
    let (mut triples, mut reps, mut out) = (100_000, 5, None);
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--triples" => triples = value.parse().map_err(|_| "invalid triple count")?,
            "--rep" => reps = value.parse().map_err(|_| "invalid repetition count")?,
            "--out" => out = Some(value),
            _ => return Err(format!("unknown flag {flag}")),
        }
    }
    if !matches!(triples, 100_000 | 1_000_000) || reps == 0 {
        return Err("expected 100000 or 1000000 triples and at least one repetition".into());
    }
    let n = triples / 5;
    let base = dataset(n);
    let mut queries = Vec::new();
    for &(name, text) in QUERIES {
        eprintln!("{triples} triples: {name}");
        queries.push(measure(&base, name, text, n, reps));
    }
    Ok((
        json!({"schema":"standing-sparql/1", "triples":triples, "repetitions":reps,
        "queries":queries, "peak_bytes":memory::process_peak()}),
        out,
    ))
}

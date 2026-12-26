//! `chronograph-bench sparql`: SPARQL queries and updates on the generated dataset of
//! `chronograph-bench rdf` (see rdf.rs), as one snapshot.
//!
//! Basic graph patterns (stars and chains joined through the subject and object adjacency of the
//! snapshot, a selective join on values, a grouped aggregate, annotations read as reifier
//! triples) and property paths (`+`, `*` over two predicates, a sequence, inverse steps) run
//! `--rep` times each on one snapshot after a first, cold query that builds the snapshot's index
//! of edge keys (timed apart). The updates run on fresh branches. Each query's result size is
//! recorded, and checked against an independent count where one is cheap.

use std::time::Instant;

use chronograph_core::Snapshot;
use chronograph_core::rdf::{self, Term};
use chronograph_core::sparql::{self, QueryOptions, QueryResult, UpdateOptions};
use serde_json::{Value, json};

const PROLOGUE: &str = "PREFIX ex: <http://example.org/> PREFIX e: <http://example.org/entity/> \
                        PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> ";

/// `(name, kind, query)`.
const QUERIES: &[(&str, &str, &str)] = &[
    (
        "star (type, label, value)",
        "bgp",
        "SELECT ?e ?l ?v { ?e a ex:Class7 ; ex:label ?l ; ex:value ?v }",
    ),
    (
        "chain of three links",
        "bgp",
        "SELECT (COUNT(*) AS ?n) { ?a ex:linksTo ?b . ?b ex:linksTo ?c . ?c ex:related ?d }",
    ),
    (
        "join of two stars on values",
        "bgp",
        "SELECT (COUNT(*) AS ?n) { ?a a ex:Class1 ; ex:value ?v . ?b a ex:Class1 ; ex:value ?v \
         FILTER(?a != ?b) }",
    ),
    (
        "address of a class",
        "bgp",
        "SELECT ?e ?city { ?e a ex:Class30 ; ex:address ?a . ?a ex:city ?city }",
    ),
    (
        "group by class",
        "bgp",
        "SELECT ?c (COUNT(?e) AS ?n) (AVG(?v) AS ?avg) { ?e a ?c ; ex:value ?v } GROUP BY ?c",
    ),
    (
        "annotations as reifier triples",
        "bgp",
        "SELECT ?r ?t ?c { ?r rdf:reifies ?t ; ex:source \"generator\" ; ex:confidence ?c }",
    ),
    (
        "linksTo+ from one entity",
        "path",
        "SELECT (COUNT(*) AS ?n) { e:0 ex:linksTo+ ?x }",
    ),
    (
        "(linksTo|related)* from one entity",
        "path",
        "SELECT (COUNT(*) AS ?n) { e:0 (ex:linksTo|ex:related)* ?x }",
    ),
    (
        "inverse sequence to one entity",
        "path",
        "SELECT ?x { ?x ex:linksTo/ex:related/^ex:related e:42 }",
    ),
    (
        "two-step reachability, all pairs",
        "path",
        "SELECT (COUNT(*) AS ?n) { ?a ex:linksTo/ex:linksTo ?b }",
    ),
    (
        "ASK path between two entities",
        "path",
        "ASK { e:1 (ex:linksTo|^ex:related)+ e:12345 }",
    ),
    // The rest needs a part of the solutions of its pattern only.
    (
        "LIMIT 10 of a predicate",
        "limit",
        "SELECT ?e ?l { ?e ex:label ?l } LIMIT 10",
    ),
    (
        "LIMIT 10 of a chain of three links",
        "limit",
        "SELECT ?a ?d { ?a ex:linksTo ?b . ?b ex:linksTo ?c . ?c ex:related ?d } LIMIT 10",
    ),
    (
        "LIMIT 5 of the distinct classes",
        "limit",
        "SELECT DISTINCT ?c { ?e a ?c } LIMIT 5",
    ),
    (
        "ASK a chain of three links",
        "ask",
        "ASK { ?a ex:linksTo ?b . ?b ex:linksTo ?c . ?c ex:related ?d }",
    ),
    (
        "ASK for a node behind a closure",
        "ask",
        "ASK { e:0 (ex:linksTo|ex:related)+ ?x }",
    ),
    (
        "EXISTS a node behind a closure, 200 times",
        "exists",
        "SELECT (COUNT(*) AS ?n) { ?e ex:value 7 FILTER EXISTS { ?e ex:linksTo+ ?x } }",
    ),
    (
        "EXISTS an annotation, 2,000 times",
        "exists",
        "SELECT (COUNT(*) AS ?n) { ?e a ex:Class7 FILTER EXISTS { ?r ex:source \"generator\" } }",
    ),
];

/// `(name, update that runs before without being timed, update)`.
const UPDATES: &[(&str, &str, &str)] = &[
    (
        "DELETE/INSERT values of a class",
        "",
        "DELETE { ?e ex:value ?v } INSERT { ?e ex:value ?w } \
         WHERE { ?e a ex:Class7 ; ex:value ?v BIND(?v + 1 AS ?w) }",
    ),
    (
        "INSERT DATA of 1,000 triples",
        "",
        "", // generated below
    ),
    (
        "INSERT blank nodes for a class",
        "",
        "INSERT { ?e ex:note [ ex:text \"checked\" ] } WHERE { ?e a ex:Class7 }",
    ),
    (
        "INSERT DATA of a blank node, not the first of the workspace",
        "INSERT DATA { [] ex:text \"first\" }",
        "INSERT DATA { [] ex:text \"second\" }",
    ),
];

fn seconds(t: Instant) -> f64 {
    t.elapsed().as_secs_f64()
}

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(f64::total_cmp);
    xs[xs.len() / 2]
}

/// The size of a result: rows, `1`/`0` for `ASK`, triples; a single `COUNT` is its value.
fn size(r: &QueryResult) -> u64 {
    match r {
        QueryResult::Solutions(s) => match s.get(0, "n") {
            Some(Term::Literal(l)) if s.len() == 1 && s.variables() == ["n"] => {
                l.lexical().parse().expect("a COUNT is an integer")
            }
            _ => s.len() as u64,
        },
        QueryResult::Boolean(b) => u64::from(*b),
        QueryResult::Graph(t) => t.len() as u64,
    }
}

fn run_query(s: &Snapshot, text: &str) -> Result<QueryResult, String> {
    sparql::query(s, &format!("{PROLOGUE}{text}"), &QueryOptions::default())
        .map_err(|e| e.to_string())
}

/// Runs the benchmark: `sparql [--entities N] [--rep N] [--out FILE]`.
pub fn main(args: Vec<String>) -> Result<(Value, Option<String>), String> {
    let (mut entities, mut reps, mut out) = (200_000usize, 3usize, None);
    let mut it = args.into_iter();
    while let Some(flag) = it.next() {
        let val = it.next().ok_or(format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--entities" => entities = val.parse().map_err(|e| format!("--entities: {e}"))?,
            "--rep" => reps = val.parse().map_err(|e| format!("--rep: {e}"))?,
            "--out" => out = Some(val),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if reps == 0 || entities == 0 {
        return Err("--rep and --entities must be at least 1".into());
    }
    let data = crate::rdf::dataset(entities);
    let t = Instant::now();
    let s = rdf::from_dataset(&data, None, "generated").map_err(|e| e.to_string())?;
    let build = seconds(t);

    // The first query that reads a predicate without a subject or object builds the index.
    let count_values = "SELECT (COUNT(*) AS ?n) { ?e ex:value ?v }";
    let t = Instant::now();
    let cold = run_query(&s, count_values)?;
    let cold_s = seconds(t);
    let t = Instant::now();
    let warm = run_query(&s, count_values)?;
    let warm_s = seconds(t);
    if size(&cold) != entities as u64 || size(&warm) != entities as u64 {
        return Err("COUNT of ex:value is not the number of entities".into());
    }

    let mut results = Vec::new();
    for &(name, kind, text) in QUERIES {
        let mut times = Vec::new();
        let mut n = 0;
        for _ in 0..reps {
            let t = Instant::now();
            let r = run_query(&s, text)?;
            times.push(seconds(t));
            n = size(&r);
        }
        results.push(json!({
            "name": name, "kind": kind, "query": text, "result_size": n,
            "times_s": times.clone(), "median_s": median(times),
        }));
    }
    // Independent checks of two results: one entity in a hundred has Class7, and every entity
    // starts exactly one chain (each has one link and one related entity).
    let star = results[0]["result_size"].as_u64().expect("size");
    let expected = (0..entities).filter(|i| i % 100 == 7).count() as u64;
    if star != expected {
        return Err(format!("star: {star} rows, expected {expected}"));
    }
    let chain = results[1]["result_size"].as_u64().expect("size");
    if chain != entities as u64 {
        return Err(format!("chain: {chain} solutions, expected {entities}"));
    }

    let insert_data: String = {
        let triples: String = (0..1000)
            .map(|i| format!("e:{i} ex:tag \"t{i}\" . "))
            .collect();
        format!("INSERT DATA {{ {triples} }}")
    };
    let mut updates = Vec::new();
    for &(name, before, text) in UPDATES {
        let text = if text.is_empty() {
            insert_data.as_str()
        } else {
            text
        };
        let mut times = Vec::new();
        let mut stats = None;
        for _ in 0..reps {
            let mut g = s.branch();
            let mut run = |text: &str| {
                sparql::update(
                    &mut g,
                    &format!("{PROLOGUE}{text}"),
                    &UpdateOptions::default(),
                )
                .map_err(|e| e.to_string())
            };
            run(before)?;
            let t = Instant::now();
            let st = run(text)?;
            times.push(seconds(t));
            stats = Some(st);
        }
        let st = stats.expect("one repetition");
        updates.push(json!({
            "name": name, "deleted": st.deleted, "inserted": st.inserted,
            "times_s": times.clone(), "median_s": median(times),
        }));
    }
    Ok((
        json!({
            "schema": "chronograph-bench-sparql/1",
            "entities": entities,
            "triples": data.len(),
            "nodes": s.node_count(),
            "edges": s.edge_count(),
            "repetitions": reps,
            "build_snapshot_s": build,
            "first_query_s": cold_s,
            "same_query_again_s": warm_s,
            "queries": results,
            "updates": updates,
        }),
        out,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queries_run_on_a_small_dataset() {
        let _serial = crate::serial();
        let (doc, _) = main(vec![
            "--entities".into(),
            "300".into(),
            "--rep".into(),
            "1".into(),
        ])
        .unwrap();
        assert_eq!(doc["queries"].as_array().unwrap().len(), QUERIES.len());
        assert_eq!(doc["queries"][0]["result_size"], 3);
        assert_eq!(doc["queries"][5]["result_size"], 15);
        assert_eq!(doc["updates"][0]["deleted"], 3);
        assert_eq!(doc["updates"][1]["inserted"], 1000);
        assert_eq!(doc["updates"][2]["inserted"], 6);
        assert_eq!(doc["updates"][3]["inserted"], 1);
        assert!(main(vec!["--rep".into(), "0".into()]).is_err());
    }
}

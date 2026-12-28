//! `chronograph-bench rdf`: throughput of the RDF parsers and serializers on a generated
//! dataset.
//!
//! The dataset is generated in code, deterministically (no random numbers): `entities` IRIs,
//! each with a type, a language-tagged label, an integer value and two links to other entities
//! (`(7919 i + 13) mod n` and `(104729 i + 7) mod n`); every tenth entity has an address, a blank
//! node with two literal properties; every twentieth link carries an annotation with two literal
//! values (folded into edge attributes). 200,000 entities give 1,090,000 triples.
//!
//! For N-Triples, Turtle and RDF/XML it times, per repetition: parsing the document into quads
//! (`parse_dataset`), parsing it into a snapshot (`parse`: quads, stable blank node labels,
//! annotation folding and the bulk build of the multigraph) and serializing that snapshot back
//! (`serialize`). The snapshots must have equal content digests, and each must survive its
//! own round trip; this is checked outside the timed blocks.
//!
//! The same snapshot is also built in other ways (`builds`): from the snapshot format
//! (`from_bytes`), as an import of its parallel edges into a new multigraph (`add_nodes` and
//! `add_parallel_edges`) and by loading the N-Triples document into a branch of a version that
//! lacks every hundredth of its lines (`load_into`, which changes only what differs).
//!
//! `appends` adds documents to branches of the snapshot (`append_into`): one person, a blank node with
//! a name and a link from an entity, then a second one, and a dataset of a hundredth of its size; and
//! the whole dataset to a workspace of one triple. The results equal the merge of the datasets.

use std::time::Instant;

use chronograph_core::rdf::{
    self, Dataset, Format, Iri, Literal, ParseOptions, Prefixes, Quad, RDF_REIFIES, RDF_TYPE, Term,
    Triple, xsd,
};
use chronograph_core::{Graph, Snapshot};
use serde_json::{Value, json};

use crate::{median, memory};

const EX: &str = "http://example.org/";

fn iri(s: &str) -> Iri {
    Iri::new(s).expect("valid IRI")
}

fn quad(s: Term, p: &Iri, o: Term) -> Quad {
    Quad::new(s, p.clone(), o, None).expect("valid quad")
}

/// The generated dataset with `entities` entities.
pub fn dataset(entities: usize) -> Dataset {
    let n = entities.max(1);
    let entity = |i: usize| Term::Iri(iri(&format!("{EX}entity/{i}")));
    let p = |name: &str| iri(&format!("{EX}{name}"));
    let (rdf_type, label, value, links, related) = (
        iri(RDF_TYPE),
        p("label"),
        p("value"),
        p("linksTo"),
        p("related"),
    );
    let (address, street, city, reifies, source, confidence) = (
        p("address"),
        p("street"),
        p("city"),
        iri(RDF_REIFIES),
        p("source"),
        p("confidence"),
    );
    let mut quads = Vec::with_capacity(n * 6);
    for i in 0..n {
        let e = entity(i);
        quads.push(quad(
            e.clone(),
            &rdf_type,
            Term::Iri(iri(&format!("{EX}Class{}", i % 100))),
        ));
        let name = Literal::lang(&format!("Entity {i}"), "en").expect("tag");
        quads.push(quad(e.clone(), &label, name.into()));
        let v = Literal::typed(&((i * 37) % 1000).to_string(), xsd::INTEGER).expect("datatype");
        quads.push(quad(e.clone(), &value, v.into()));
        let target = entity((i * 7919 + 13) % n);
        quads.push(quad(e.clone(), &links, target.clone()));
        quads.push(quad(e.clone(), &related, entity((i * 104_729 + 7) % n)));
        if i % 10 == 0 {
            let a = Term::blank(&format!("a{i}")).expect("label");
            quads.push(quad(e.clone(), &address, a.clone()));
            quads.push(quad(
                a.clone(),
                &street,
                Literal::string(&format!("{i} Main Street")).into(),
            ));
            quads.push(quad(
                a,
                &city,
                Literal::string(&format!("City {}", i % 977)).into(),
            ));
        }
        if i % 20 == 0 {
            let r = Term::blank(&format!("r{i}")).expect("label");
            let t = Triple::new(e.clone(), links.clone(), target).expect("triple");
            quads.push(quad(r.clone(), &reifies, t.into()));
            quads.push(quad(
                r.clone(),
                &source,
                Literal::string("generator").into(),
            ));
            let c = Literal::typed("5.0E-1", xsd::DOUBLE).expect("datatype");
            quads.push(quad(r, &confidence, c.into()));
        }
    }
    Dataset::from_quads(quads)
}

fn seconds(t: Instant) -> f64 {
    t.elapsed().as_secs_f64()
}

/// Times `reps` runs of `build`, whose results must equal `expected`.
fn timed(reps: usize, expected: &Snapshot, build: impl Fn() -> Snapshot) -> Value {
    let mut times = Vec::new();
    for _ in 0..reps {
        let t = Instant::now();
        let s = build();
        times.push(seconds(t));
        assert_eq!(s.content_digest(), expected.content_digest());
    }
    json!({ "seconds": times, "median_s": median(times.clone()) })
}

/// Times the other ways to build `s`, the snapshot of the N-Triples document `text`.
fn builds(s: &Snapshot, text: &str, reps: usize) -> Value {
    let options = ParseOptions::default();
    let bytes = s.to_bytes();
    let nodes = s.nodes();
    let edges = s.parallel_edges().expect("a multigraph");
    let older: Vec<&str> = text
        .split_inclusive('\n')
        .enumerate()
        .filter(|(i, _)| i % 100 != 99)
        .map(|(_, line)| line)
        .collect();
    let older = rdf::parse(&older.concat(), Format::NTriples, &options, "").expect("fewer lines");
    json!({
        "from_bytes": timed(reps, s, || Snapshot::from_bytes(&bytes).expect("the bytes of a snapshot")),
        "add_parallel_edges": timed(reps, s, || {
            let mut g = Graph::new_multi(true);
            g.add_nodes(&nodes).expect("distinct nodes");
            g.add_parallel_edges(edges.iter().map(|e| {
                let attrs = e.attrs.iter().map(|(k, x)| (&**k, x.clone()));
                (&*e.u, &*e.v, Some(&*e.key), e.weight, attrs)
            }))
            .expect("distinct keys");
            g.commit("")
        }),
        "load_into_older": timed(reps, s, || {
            let mut g = older.branch();
            rdf::load_into(&mut g, text, Format::NTriples, &options).expect("the same document");
            g.commit("")
        }),
    })
}

/// Times appends to branches of `s`, the snapshot of `data`.
fn appends(s: &Snapshot, data: &Dataset, entities: usize, reps: usize) -> Value {
    let options = ParseOptions::default();
    let append = |g: &mut Graph, doc: &str| {
        let t = Instant::now();
        rdf::append_into(g, doc, Format::NTriples, &options).expect("a valid document");
        seconds(t)
    };
    let person = |name| format!("_:p <{EX}name> \"{name}\" .\n<{EX}entity/0> <{EX}knows> _:p .\n");
    let part = dataset(entities.div_ceil(100)).to_nquads();
    let part = part.replace(&format!("<{EX}entity/"), &format!("<{EX}more/"));
    let single = format!("<{EX}a> <{EX}b> <{EX}c> .");
    let (mut first, mut second, mut some, mut all) = (vec![], vec![], vec![], vec![]);
    for _ in 0..reps {
        let mut g = s.branch();
        first.push(append(&mut g, &person("Ann")));
        second.push(append(&mut g, &person("Ben")));
        drop(g);
        let mut g = s.branch();
        some.push(append(&mut g, &part));
        let more = rdf::parse_dataset(&part, Format::NTriples, None).expect("a valid document");
        let expected = rdf::from_dataset(&data.clone().merge(more), None, "").expect("a dataset");
        assert_eq!(g.commit("").content_digest(), expected.content_digest());
        let mut g = Graph::new_multi(true);
        rdf::load_into(&mut g, &single, Format::NTriples, &options).expect("a triple");
        all.push(append(&mut g, &data.to_nquads()));
        assert_eq!(g.commit("").node_count(), s.node_count() + 2);
    }
    let of = |times: Vec<f64>| json!({ "median_s": median(times.clone()), "seconds": times });
    json!({
        "first_person": of(first),
        "second_person": of(second),
        "hundredth": of(some),
        "everything_to_one_triple": of(all),
    })
}

/// Runs the benchmark: `rdf [--entities N] [--rep N] [--out FILE]`.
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
    let t = Instant::now();
    let data = dataset(entities);
    let generate = seconds(t);
    let mut prefixes = Prefixes::new();
    prefixes.insert("ex", EX).expect("prefix");
    prefixes
        .insert("e", &format!("{EX}entity/"))
        .expect("prefix");
    let mut results = Vec::new();
    let mut digests = Vec::new();
    let (mut others, mut appended) = (Value::Null, Value::Null);
    for format in [Format::NTriples, Format::Turtle, Format::RdfXml] {
        let text = rdf::write(&data, format, &prefixes).map_err(|e| e.to_string())?;
        let (mut quads_s, mut parse_s, mut write_s) = (Vec::new(), Vec::new(), Vec::new());
        let mut snapshot: Option<Snapshot> = None;
        let mut written = String::new();
        let mut held = 0;
        for _ in 0..reps {
            let t = Instant::now();
            let ds = rdf::parse_dataset(&text, format, None).map_err(|e| e.to_string())?;
            quads_s.push(seconds(t));
            assert_eq!(ds.len(), data.len());
            drop(ds);
            drop(snapshot.take());
            let before = memory::live();
            let t = Instant::now();
            let s = rdf::parse(&text, format, &ParseOptions::default(), "")
                .map_err(|e| e.to_string())?;
            parse_s.push(seconds(t));
            held = memory::live() - before;
            let t = Instant::now();
            written = rdf::serialize(&s, format, &prefixes).map_err(|e| e.to_string())?;
            write_s.push(seconds(t));
            snapshot = Some(s);
        }
        let s = snapshot.expect("one repetition");
        let back = rdf::parse(&written, format, &ParseOptions::default(), "")
            .map_err(|e| e.to_string())?;
        if back.content_digest() != s.content_digest() {
            return Err(format!("{format:?} round trip changed the snapshot"));
        }
        digests.push(s.content_digest_hex());
        if format == Format::NTriples {
            others = builds(&s, &text, reps);
            appended = appends(&s, &data, entities, reps);
        }
        let n = data.len() as f64;
        let (q, p, w) = (
            median(quads_s.clone()),
            median(parse_s.clone()),
            median(write_s.clone()),
        );
        results.push(json!({
            "format": format.name(),
            "bytes": text.len(),
            "triples": data.len(),
            "nodes": s.node_count(),
            "edges": s.edge_count(),
            "snapshot_heap_bytes": held,
            "parse_quads_s": quads_s, "parse_snapshot_s": parse_s, "serialize_s": write_s,
            "median_parse_quads_s": q, "median_parse_snapshot_s": p, "median_serialize_s": w,
            "parse_quads_triples_per_s": n / q, "parse_snapshot_triples_per_s": n / p,
            "serialize_triples_per_s": n / w,
            "parse_quads_mb_per_s": text.len() as f64 / q / 1e6,
            "parse_snapshot_mb_per_s": text.len() as f64 / p / 1e6,
            "serialize_mb_per_s": written.len() as f64 / w / 1e6,
        }));
    }
    if !digests.windows(2).all(|w| w[0] == w[1]) {
        return Err("N-Triples, Turtle and RDF/XML gave different snapshots".into());
    }
    Ok((
        json!({
            "schema": "chronograph-bench-rdf/1",
            "entities": entities,
            "triples": data.len(),
            "repetitions": reps,
            "generate_s": generate,
            "digest": digests[0],
            "results": results,
            "builds": others,
            "appends": appended,
        }),
        out,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_generated_dataset_round_trips_in_both_formats() {
        let _serial = crate::serial();
        let data = dataset(200);
        assert_eq!(data.len(), 200 * 5 + 20 * 3 + 10 * 3);
        let (doc, _) = main(vec![
            "--entities".into(),
            "200".into(),
            "--rep".into(),
            "1".into(),
        ])
        .unwrap();
        assert_eq!(doc["triples"], 1090);
        assert!(main(vec!["--rep".into(), "0".into()]).is_err());
        assert!(main(vec!["--bogus".into(), "1".into()]).is_err());
    }
}

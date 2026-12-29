//! The W3C RDF test suites, vendored under `tests/data/w3c` (licenses and sources in
//! `tests/data/w3c/LICENSE.md`): the N-Triples, N-Quads, Turtle, TriG and RDF/XML syntax,
//! evaluation and canonical-form tests of RDF 1.1 and RDF 1.2, and the RDFC-1.0 canonicalization
//! tests.
//!
//! Manifests are read with the library's own Turtle parser; the number of tests of every kind is
//! pinned, so that a parser defect cannot silently drop tests. Evaluation results are compared by
//! isomorphism (equal RDFC-1.0 canonical forms, which the RDFC-1.0 tests check independently).
//! Every input that parses is also taken through the snapshot mapping and back, and through the
//! canonical N-Quads and Turtle/TriG writers, and must come back as the same snapshot.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use chronograph_core::Error;
use chronograph_core::rdf::{
    self, CanonicalOptions, Dataset, Format, HashAlgorithm, ParseOptions, Prefixes, Quad,
    RDF_FIRST, RDF_NIL, RDF_REST, RDF_TYPE, Term,
};

const MF: &str = "http://www.w3.org/2001/sw/DataAccess/tests/test-manifest#";
const RDFT: &str = "http://www.w3.org/ns/rdftest#";
const RDFC: &str = "https://w3c.github.io/rdf-canon/tests/vocab#";
const RDF_TESTS: &str = "https://w3c.github.io/rdf-tests/";
const RDF_CANON: &str = "https://w3c.github.io/rdf-canon/";

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/w3c")
}

fn local_path(iri: &str) -> PathBuf {
    if let Some(rest) = iri.strip_prefix(RDF_TESTS) {
        data().join("rdf-tests").join(rest)
    } else if let Some(rest) = iri.strip_prefix(RDF_CANON) {
        data().join("rdf-canon").join(rest)
    } else {
        panic!("unexpected test IRI {iri}")
    }
}

fn read(iri: &str) -> String {
    let path = local_path(iri);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    rdf::decode(&bytes)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .to_string()
}

/// Subject → (predicate, object) of a manifest.
struct Graph {
    by_subject: HashMap<Term, Vec<(String, Term)>>,
}

impl Graph {
    fn objects(&self, s: &Term, p: &str) -> Vec<&Term> {
        self.by_subject
            .get(s)
            .map(|v| v.iter().filter(|(q, _)| q == p).map(|(_, o)| o).collect())
            .unwrap_or_default()
    }

    fn one(&self, s: &Term, p: &str) -> Option<&Term> {
        self.objects(s, p).first().copied()
    }

    fn list(&self, head: &Term) -> Vec<Term> {
        let mut out = Vec::new();
        let mut cur = head.clone();
        while cur.as_iri() != Some(RDF_NIL) {
            out.push(self.one(&cur, RDF_FIRST).expect("rdf:first").clone());
            cur = self.one(&cur, RDF_REST).expect("rdf:rest").clone();
        }
        out
    }
}

#[derive(Debug)]
struct Test {
    id: String,
    kind: String,
    action: String,
    result: Option<String>,
    hash: HashAlgorithm,
}

fn manifest(iri: &str, out: &mut Vec<Test>) {
    let text = read(iri);
    let dataset = rdf::parse_dataset(&text, Format::Turtle, Some(iri))
        .unwrap_or_else(|e| panic!("manifest {iri}: {e}"));
    let mut by_subject: HashMap<Term, Vec<(String, Term)>> = HashMap::new();
    for q in dataset.quads() {
        by_subject
            .entry(q.subject().clone())
            .or_default()
            .push((q.predicate().as_str().to_string(), q.object().clone()));
    }
    let g = Graph { by_subject };
    let manifest_class = format!("{MF}Manifest");
    let root = g
        .by_subject
        .iter()
        .find(|(_, props)| {
            props
                .iter()
                .any(|(p, o)| p == RDF_TYPE && o.as_iri() == Some(&manifest_class))
        })
        .map(|(s, _)| s.clone())
        .unwrap_or_else(|| panic!("no mf:Manifest in {iri}"));
    for include in g.objects(&root, &format!("{MF}include")) {
        for m in g.list(include) {
            manifest(m.as_iri().expect("manifest IRI"), out);
        }
    }
    for entries in g.objects(&root, &format!("{MF}entries")) {
        for entry in g.list(entries) {
            let kind = g
                .objects(&entry, RDF_TYPE)
                .iter()
                .filter_map(|t| t.as_iri())
                .find_map(|t| t.strip_prefix(RDFT).or_else(|| t.strip_prefix(RDFC)))
                .unwrap_or_else(|| panic!("test {entry} has no test type"))
                .to_string();
            let iri_of = |p: &str| g.one(&entry, p).and_then(Term::as_iri).map(str::to_string);
            let hash = match g.one(&entry, &format!("{RDFC}hashAlgorithm")) {
                Some(Term::Literal(l)) => HashAlgorithm::from_name(l.lexical()).expect("hash name"),
                _ => HashAlgorithm::Sha256,
            };
            out.push(Test {
                id: entry.to_string(),
                kind,
                action: iri_of(&format!("{MF}action")).expect("mf:action"),
                result: iri_of(&format!("{MF}result")),
                hash,
            });
        }
    }
}

fn isomorphic(a: &Dataset, b: &Dataset) -> bool {
    a.is_isomorphic(b, &CanonicalOptions::default())
        .expect("canonicalization within the work limit")
}

/// Parses `input` into a snapshot and checks the round trips of the mapping and the writers.
fn round_trip(input: &str, format: Format, base: &str, raw: &Dataset) -> Result<(), String> {
    let options = ParseOptions {
        base: Some(base.to_string()),
        ..ParseOptions::default()
    };
    let s = rdf::parse(input, format, &options, "").map_err(|e| format!("parse: {e}"))?;
    let back = rdf::to_dataset(&s).map_err(|e| format!("to_dataset: {e}"))?;
    if !isomorphic(&back, raw) {
        return Err(format!(
            "the snapshot does not hold the parsed dataset:\n{}\nvs\n{}",
            back.to_nquads(),
            raw.to_nquads()
        ));
    }
    let writers: &[Format] = if format.has_datasets() {
        &[Format::NQuads, Format::TriG]
    } else if format == Format::RdfXml {
        &[Format::NTriples, Format::Turtle, Format::RdfXml]
    } else {
        &[Format::NTriples, Format::Turtle]
    };
    for &w in writers {
        let text =
            rdf::serialize(&s, w, &Prefixes::new()).map_err(|e| format!("serialize {w:?}: {e}"))?;
        let again = rdf::parse(&text, w, &ParseOptions::default(), "")
            .map_err(|e| format!("parse the {w:?} output: {e}\n{text}"))?;
        if again.content_digest() != s.content_digest() {
            return Err(format!("{w:?} round trip changed the snapshot:\n{text}"));
        }
    }
    if !format.has_datasets() && format != Format::RdfXml {
        match rdf::serialize(&s, Format::RdfXml, &Prefixes::new()) {
            Ok(text) => {
                let again = rdf::parse(&text, Format::RdfXml, &ParseOptions::default(), "")
                    .map_err(|e| format!("parse the RdfXml output: {e}\n{text}"))?;
                if again.content_digest() != s.content_digest() {
                    return Err(format!("RdfXml round trip changed the snapshot:\n{text}"));
                }
            }
            Err(Error::InvalidArgument(_)) => {}
            Err(e) => return Err(format!("unexpected RdfXml serialize error: {e}")),
        }
    }
    Ok(())
}

fn format_of(kind: &str) -> Format {
    if kind.starts_with("TestNTriples") {
        Format::NTriples
    } else if kind.starts_with("TestNQuads") || kind.starts_with("RDFC10") {
        Format::NQuads
    } else if kind.starts_with("TestTurtle") {
        Format::Turtle
    } else if kind.starts_with("TestTrig") {
        Format::TriG
    } else if kind.starts_with("TestXML") {
        Format::RdfXml
    } else {
        panic!("unknown test kind {kind}")
    }
}

fn json_map(text: &str) -> BTreeMap<String, String> {
    let strings: Vec<&str> = text.split('"').skip(1).step_by(2).collect();
    strings
        .chunks(2)
        .map(|kv| (kv[0].to_string(), kv[1].to_string()))
        .collect()
}

/// Runs one test; `Err` describes a failure.
fn run(t: &Test, round_trips: &mut usize) -> Result<(), String> {
    let format = format_of(&t.kind);
    let input = read(&t.action);
    let dropped = rdf::Dropped::default();
    let parsed = ParseOptions {
        base: Some(t.action.clone()),
        dropped: Some(dropped.clone()),
        ..ParseOptions::default()
    }
    .parse_dataset(&input, format);
    let kind = t.kind.as_str();
    if kind.ends_with("NegativeSyntax") || kind.ends_with("NegativeEval") {
        return match parsed {
            Err(Error::RdfSyntax { .. }) => Ok(()),
            Err(e) => Err(format!("rejected, but not as a syntax error: {e}")),
            Ok(d) => Err(format!("accepted invalid input:\n{}", d.to_nquads())),
        };
    }
    let dataset = parsed.map_err(|e| format!("rejected valid input: {e}"))?;
    match kind {
        _ if kind.ends_with("PositiveSyntax") => {}
        "TestTurtleEval" | "TestTrigEval" | "TestXMLEval" => {
            let result = t.result.as_deref().expect("eval test result");
            let result_format = if kind == "TestTrigEval" {
                Format::NQuads
            } else {
                Format::NTriples
            };
            let expected = rdf::parse_dataset(&read(result), result_format, None)
                .map_err(|e| format!("result file: {e}"))?;
            if t.action.ends_with("rdf12-xml-tt-01.rdf") {
                assert!(expected.quads().is_empty());
                assert_eq!(dropped.count(), 1);
                let entry = &dropped.entries()[0];
                assert_eq!(entry.reason, rdf::DropReason::UnknownParseType);
                assert_eq!(entry.value, "Triple");
                assert_eq!((entry.line, entry.column), (6, 14));
                assert_eq!(entry.offset, input.find("rdf:parseType").unwrap());
            } else {
                assert_eq!(dropped.count(), 0, "{}", t.action);
            }
            if !isomorphic(&dataset, &expected) {
                return Err(format!(
                    "not isomorphic to the expected result:\n{}\nexpected:\n{}",
                    dataset.to_nquads(),
                    expected.to_nquads()
                ));
            }
        }
        "TestNTriplesPositiveC14N" | "TestNQuadsPositiveC14N" => {
            // Canonical N-Triples fixes the form of each statement; the tests keep the document
            // order (the writers additionally sort the lines).
            let expected = read(t.result.as_deref().expect("c14n result"));
            let mut lines = String::new();
            rdf::parse_quads(&input, format, None, |q: Quad| {
                lines.push_str(&q.to_nquads());
                Ok(())
            })
            .map_err(|e| e.to_string())?;
            if lines != expected {
                return Err(format!(
                    "canonical form differs:\n{lines}expected:\n{expected}"
                ));
            }
        }
        "RDFC10EvalTest" | "RDFC10MapTest" | "RDFC10NegativeEvalTest" => {
            let options = CanonicalOptions {
                hash: t.hash,
                work_limit: None,
            };
            let canonical = dataset.canonicalize(&options);
            if kind == "RDFC10NegativeEvalTest" {
                return match canonical {
                    Err(Error::LimitExceeded(_)) => Ok(()),
                    Err(e) => Err(format!("failed, but not at the work limit: {e}")),
                    Ok(_) => Err("canonicalized a poison dataset within the work limit".into()),
                };
            }
            let canonical = canonical.map_err(|e| format!("canonicalize: {e}"))?;
            let expected = read(t.result.as_deref().expect("RDFC result"));
            if kind == "RDFC10EvalTest" {
                if canonical.nquads() != expected {
                    return Err(format!(
                        "canonical N-Quads differ:\n{}expected:\n{expected}",
                        canonical.nquads()
                    ));
                }
            } else {
                let issued: BTreeMap<String, String> = canonical.issued().iter().cloned().collect();
                if issued != json_map(&expected) {
                    return Err(format!(
                        "issued identifiers {issued:?}, expected {expected}"
                    ));
                }
            }
            return Ok(());
        }
        other => panic!("unhandled test kind {other}"),
    }
    round_trip(&input, format, &t.action, &dataset)?;
    *round_trips += 1;
    Ok(())
}

/// Tests that are not run, with the reason.
const EXCLUDED: &[(&str, &str)] = &[];

#[test]
fn w3c_rdf_test_suites() {
    let mut tests = Vec::new();
    for suite in [
        "rdf/rdf11/rdf-n-triples",
        "rdf/rdf11/rdf-n-quads",
        "rdf/rdf11/rdf-turtle",
        "rdf/rdf11/rdf-trig",
        "rdf/rdf11/rdf-xml",
        "rdf/rdf12/rdf-n-triples",
        "rdf/rdf12/rdf-n-quads",
        "rdf/rdf12/rdf-turtle",
        "rdf/rdf12/rdf-trig",
        "rdf/rdf12/rdf-xml",
    ] {
        manifest(&format!("{RDF_TESTS}{suite}/manifest.ttl"), &mut tests);
    }
    manifest(&format!("{RDF_CANON}tests/manifest.ttl"), &mut tests);
    let mut counts: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut failures = Vec::new();
    let mut round_trips = 0;
    for t in &tests {
        let entry = counts.entry(&t.kind).or_default();
        if let Some((_, why)) = EXCLUDED.iter().find(|(id, _)| t.id.ends_with(id)) {
            println!("excluded {}: {why}", t.id);
            continue;
        }
        entry.0 += 1;
        match run(t, &mut round_trips) {
            Ok(()) => entry.1 += 1,
            Err(why) => failures.push(format!("{} ({}): {why}", t.id, t.kind)),
        }
    }
    for (kind, (ran, passed)) in &counts {
        println!("{kind}: {passed}/{ran} passed");
    }
    println!(
        "{} tests, {} excluded, {round_trips} inputs round-tripped through snapshots and writers",
        tests.len(),
        EXCLUDED.len()
    );
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n\n")
    );
    // The manifests list these numbers of tests (counted independently with rdflib when the
    // suites were vendored); a defect in the manifest reader must not drop tests silently.
    let expected: BTreeMap<&str, usize> = [
        ("RDFC10EvalTest", 64),
        ("RDFC10MapTest", 21),
        ("RDFC10NegativeEvalTest", 1),
        ("TestNQuadsNegativeSyntax", 58),
        ("TestNQuadsPositiveC14N", 41),
        ("TestNQuadsPositiveSyntax", 60),
        ("TestNTriplesNegativeSyntax", 55),
        ("TestNTriplesPositiveC14N", 41),
        ("TestNTriplesPositiveSyntax", 49),
        ("TestTrigEval", 169),
        ("TestTrigNegativeSyntax", 129),
        ("TestTrigPositiveSyntax", 123),
        ("TestTurtleEval", 177),
        ("TestTurtleNegativeSyntax", 130),
        ("TestTurtlePositiveSyntax", 115),
        ("TestXMLEval", 155),
        ("TestXMLNegativeSyntax", 42),
    ]
    .into_iter()
    .collect();
    let found: BTreeMap<&str, usize> = counts.iter().map(|(k, (ran, _))| (*k, *ran)).collect();
    assert_eq!(found, expected);
    assert_eq!(round_trips, 930);
}

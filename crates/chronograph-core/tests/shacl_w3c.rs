//! The SHACL Core and SHACL-SPARQL tests of the W3C SHACL test suite, vendored under
//! `tests/data/shacl` (license and source in `tests/data/shacl/LICENSE.md`).
//!
//! Manifests are read with the library's own Turtle parser, and the number of tests is pinned.
//! Each test validates its data graph against its shapes graph; the report graph is compared with
//! the expected one by isomorphism after the filtering the test suite prescribes: only the
//! report's and the results' types, `sh:result`, `sh:conforms`, `sh:focusNode`,
//! `sh:resultPath` (with its path structure), `sh:resultSeverity`, `sh:sourceConstraint`,
//! `sh:sourceConstraintComponent`, `sh:sourceShape` and `sh:value`, plus the
//! `sh:resultMessage` triples whose objects the expected report mentions ("full compliance").
//! Every test is also validated again incrementally: built on an empty version of the data and
//! moved to the full data with `at` (dynamic policy), and moved back to an empty version, the
//! results must equal the fresh validation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use chronograph_core::rdf::{
    self, CanonicalOptions, Dataset, Format, ParseOptions, Quad, RDF_FIRST, RDF_NIL, RDF_REST,
    RDF_TYPE, Term,
};
use chronograph_core::shacl::{Shapes, Validator};
use chronograph_core::{Graph, UpdateMode, UpdatePolicy};

const MF: &str = "http://www.w3.org/2001/sw/DataAccess/tests/test-manifest#";
const SHT: &str = "http://www.w3.org/ns/shacl-test#";
const SH: &str = "http://www.w3.org/ns/shacl#";
const BASE: &str = "https://w3c.github.io/data-shapes/data-shapes-test-suite/tests/";

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/shacl")
}

fn local_path(iri: &str) -> PathBuf {
    let rest = iri
        .strip_prefix(BASE)
        .unwrap_or_else(|| panic!("unexpected IRI {iri}"));
    data().join(rest)
}

fn read(iri: &str) -> String {
    let path = local_path(iri);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    rdf::decode(&bytes)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .to_string()
}

/// Subject → (predicate, object) of a parsed document.
struct Doc {
    quads: Vec<Quad>,
    by_subject: HashMap<Term, Vec<(String, Term)>>,
}

impl Doc {
    fn load(iri: &str) -> Doc {
        let dataset = rdf::parse_dataset(&read(iri), Format::Turtle, Some(iri))
            .unwrap_or_else(|e| panic!("{iri}: {e}"));
        let mut by_subject: HashMap<Term, Vec<(String, Term)>> = HashMap::new();
        for q in dataset.quads() {
            by_subject
                .entry(q.subject().clone())
                .or_default()
                .push((q.predicate().as_str().to_string(), q.object().clone()));
        }
        Doc {
            quads: dataset.into_quads(),
            by_subject,
        }
    }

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

struct Test {
    id: String,
    data: String,
    shapes: String,
    /// The manifest file and the node of the expected report, or `None` for `sht:Failure`.
    expected: Option<(String, Term)>,
}

fn manifest(iri: &str, out: &mut Vec<Test>) {
    let doc = Doc::load(iri);
    let manifest_class = format!("{MF}Manifest");
    let root = doc
        .by_subject
        .iter()
        .find(|(_, props)| {
            props
                .iter()
                .any(|(p, o)| p == RDF_TYPE && o.as_iri() == Some(&manifest_class))
        })
        .map(|(s, _)| s.clone())
        .unwrap_or_else(|| panic!("no mf:Manifest in {iri}"));
    let mut includes: Vec<String> = doc
        .objects(&root, &format!("{MF}include"))
        .iter()
        .map(|t| t.as_iri().expect("manifest IRI").to_string())
        .collect();
    includes.sort();
    for m in includes {
        manifest(&m, out);
    }
    for entries in doc.objects(&root, &format!("{MF}entries")) {
        for entry in doc.list(entries) {
            let types = doc.objects(&entry, RDF_TYPE);
            assert!(
                types
                    .iter()
                    .any(|t| t.as_iri() == Some(&format!("{SHT}Validate"))),
                "{entry} is not a sht:Validate test"
            );
            let status = doc.one(&entry, &format!("{MF}status"));
            let status = status.and_then(Term::as_iri).expect("mf:status");
            let expected = if iri.ends_with(PROPOSED) {
                "proposed"
            } else {
                "approved"
            };
            assert_eq!(status, format!("{SHT}{expected}"), "{entry}");
            let action = doc.one(&entry, &format!("{MF}action")).expect("mf:action");
            let graph = |p: &str| {
                doc.one(action, &format!("{SHT}{p}"))
                    .and_then(Term::as_iri)
                    .expect("a graph IRI")
                    .to_string()
            };
            let result = doc.one(&entry, &format!("{MF}result")).expect("mf:result");
            let expected = if result.as_iri() == Some(&format!("{SHT}Failure")) {
                None
            } else {
                Some((iri.to_string(), result.clone()))
            };
            out.push(Test {
                id: entry.as_iri().expect("test IRI").to_string(),
                data: graph("dataGraph"),
                shapes: graph("shapesGraph"),
                expected,
            });
        }
    }
}

/// The report-related predicates the comparison keeps.
fn kept(p: &str) -> bool {
    matches!(
        p.strip_prefix(SH),
        Some(
            "result"
                | "conforms"
                | "focusNode"
                | "resultPath"
                | "resultSeverity"
                | "sourceConstraint"
                | "sourceConstraintComponent"
                | "sourceShape"
                | "value"
        )
    )
}

/// The expected report: the triples of the report node, of its results and of the blank nodes of
/// their paths.
fn expected_graph(doc: &Doc, report: &Term) -> Dataset {
    let triples_of = |s: &Term| -> Vec<Quad> {
        doc.quads
            .iter()
            .filter(|q| q.subject() == s)
            .cloned()
            .collect()
    };
    let mut out: Vec<Quad> = triples_of(report);
    for result in doc.objects(report, &format!("{SH}result")) {
        out.extend(triples_of(result));
        let mut stack: Vec<Term> = doc
            .objects(result, &format!("{SH}resultPath"))
            .into_iter()
            .cloned()
            .collect();
        let mut seen: HashSet<Term> = HashSet::new();
        while let Some(node) = stack.pop() {
            if !matches!(node, Term::BlankNode(_)) || !seen.insert(node.clone()) {
                continue;
            }
            for q in triples_of(&node) {
                stack.push(q.object().clone());
                out.push(q);
            }
        }
    }
    Dataset::from_quads(out)
}

/// Whether `p` builds path structures (lists and path operators).
fn path_predicate(p: &str) -> bool {
    p == RDF_FIRST
        || p == RDF_REST
        || p.strip_prefix(SH).is_some_and(|l| {
            matches!(
                l,
                "inversePath"
                    | "alternativePath"
                    | "zeroOrMorePath"
                    | "oneOrMorePath"
                    | "zeroOrOnePath"
            )
        })
}

/// The actual report filtered as the test suite prescribes.
fn filtered(actual: &Dataset, expected: &Dataset) -> Dataset {
    let messages: HashSet<&Term> = expected
        .quads()
        .iter()
        .filter(|q| q.predicate().as_str() == format!("{SH}resultMessage"))
        .map(Quad::object)
        .collect();
    Dataset::from_quads(
        actual
            .quads()
            .iter()
            .filter(|q| {
                let p = q.predicate().as_str();
                kept(p)
                    || p == RDF_TYPE
                    || path_predicate(p)
                    || (p == format!("{SH}resultMessage") && messages.contains(q.object()))
            })
            .cloned(),
    )
}

fn snapshot(iri: &str) -> chronograph_core::Snapshot {
    let options = ParseOptions {
        base: Some(iri.to_string()),
        ..ParseOptions::default()
    };
    rdf::parse(&read(iri), Format::Turtle, &options, iri).unwrap_or_else(|e| panic!("{iri}: {e}"))
}

/// Validates the data incrementally from an empty version and back, checking each version
/// against a fresh validation.
fn incremental(data: &chronograph_core::Snapshot, shapes: &Shapes) -> Result<(), String> {
    let doc =
        rdf::serialize(data, Format::NQuads, &Default::default()).map_err(|e| e.to_string())?;
    let mut g = Graph::new_multi(true);
    let empty = g.commit("empty");
    let index = Validator::build_with(&empty, shapes, UpdatePolicy::Dynamic, None)
        .map_err(|e| e.to_string())?;
    rdf::load_into(&mut g, &doc, Format::NQuads, &ParseOptions::default())
        .map_err(|e| e.to_string())?;
    let full = g.commit("full");
    let moved = index.at(&full).map_err(|e| e.to_string())?;
    let fresh = Validator::build(&full, shapes).map_err(|e| e.to_string())?;
    if moved.results() != fresh.results() {
        return Err(format!(
            "incremental results differ from a fresh validation ({:?}):\n{:#?}\nvs\n{:#?}",
            moved.stats(),
            moved.results(),
            fresh.results()
        ));
    }
    if moved.focus_node_count() != fresh.focus_node_count() {
        return Err("focus node counts differ".into());
    }
    rdf::load_into(&mut g, "", Format::NQuads, &ParseOptions::default())
        .map_err(|e| e.to_string())?;
    let back = moved
        .at(&g.commit("empty again"))
        .map_err(|e| e.to_string())?;
    let fresh_back = Validator::build(back.snapshot(), shapes).map_err(|e| e.to_string())?;
    if back.results() != fresh_back.results() || back.mode() == UpdateMode::Build {
        return Err("moving back to an empty graph differs from a fresh validation".into());
    }
    Ok(())
}

fn run(t: &Test) -> Result<(), String> {
    let data = snapshot(&t.data);
    let shapes_snapshot = if t.shapes == t.data {
        data.clone()
    } else {
        snapshot(&t.shapes)
    };
    let shapes = Shapes::from_snapshot(&shapes_snapshot);
    let Some((manifest, node)) = &t.expected else {
        return match shapes.and_then(|s| Validator::build(&data, &s)) {
            Err(_) => Ok(()),
            Ok(_) => Err("validation should have failed".into()),
        };
    };
    let shapes = shapes.map_err(|e| format!("shapes: {e}"))?;
    let report = Validator::build(&data, &shapes)
        .map_err(|e| format!("validation failed: {e}"))?
        .report();
    let doc = Doc::load(manifest);
    let expected = expected_graph(&doc, node);
    let actual = filtered(&report.to_dataset().map_err(|e| e.to_string())?, &expected);
    let same = actual
        .is_isomorphic(&expected, &CanonicalOptions::default())
        .map_err(|e| e.to_string())?;
    if !same {
        return Err(format!(
            "report differs:\n{}\nexpected:\n{}",
            actual.to_nquads(),
            expected.to_nquads()
        ));
    }
    incremental(&data, &shapes)
}

/// A proposed test that no manifest of the suite names.
const PROPOSED: &str = "sparql/component/nodeValidator-001.ttl";

/// The tests of optional features that are not supported, with the feature. The Recommendation asks
/// for a failure, which they must report.
const UNSUPPORTED: &[(&str, &str)] = &[(
    "sparql/pre-binding/shapesGraph-001",
    "the pre-bound variables $shapesGraph and $currentShape",
)];

/// Runs the tests of one part of the suite, which must have these numbers of tests in its
/// directories.
fn suite(part: &str, expected: &[(&str, usize)]) {
    let mut tests = Vec::new();
    manifest(&format!("{BASE}{part}/manifest.ttl"), &mut tests);
    if PROPOSED.starts_with(part) {
        manifest(&format!("{BASE}{PROPOSED}"), &mut tests);
    }
    let mut by_dir: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut failures = Vec::new();
    let mut unsupported = 0;
    let mut ids = BTreeSet::new();
    for t in &mut tests {
        assert!(ids.insert(t.id.clone()), "duplicate test {}", t.id);
        let dir = t.id[BASE.len()..]
            .rsplit_once('/')
            .map_or("", |(d, _)| d)
            .to_string();
        if let Some((_, what)) = UNSUPPORTED.iter().find(|(id, _)| t.id.ends_with(id)) {
            println!("{}: {what}, which must fail", t.id);
            t.expected = None;
            unsupported += 1;
        }
        let entry = by_dir.entry(dir).or_default();
        entry.0 += 1;
        match run(t) {
            Ok(()) => entry.1 += 1,
            Err(why) => failures.push(format!("{}: {why}", t.id)),
        }
    }
    for (dir, (ran, passed)) in &by_dir {
        println!("{dir}: {passed}/{ran} passed");
    }
    println!("{} tests, {unsupported} unsupported", tests.len());
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n\n")
    );
    // The manifests list these numbers of tests (counted independently with rdflib when the
    // suite was vendored); a defect in the manifest reader must not drop tests silently.
    let found: BTreeMap<&str, usize> = by_dir.iter().map(|(d, (n, _))| (d.as_str(), *n)).collect();
    assert_eq!(found, expected.iter().copied().collect());
}

#[test]
fn w3c_shacl_core_tests() {
    suite(
        "core",
        &[
            ("core/complex", 2),
            ("core/misc", 5),
            ("core/node", 32),
            ("core/path", 13),
            ("core/property", 38),
            ("core/targets", 7),
            ("core/validation-reports", 1),
        ],
    );
}

#[test]
fn w3c_shacl_sparql_tests() {
    suite(
        "sparql",
        &[
            ("sparql/component", 4),
            ("sparql/node", 4),
            ("sparql/pre-binding", 14),
            ("sparql/property", 1),
        ],
    );
}

//! SHACL validation and its incremental revalidation: randomized version histories against a
//! fresh validation of every version, and targeted cases for paths, targets, the class
//! hierarchy, policies, budgets, statistics, sharing, named graphs, reports and errors.

mod common;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use chronograph_core::datalog::DatalogOptions;
use chronograph_core::ontology::{Profile, Reasoner};
use chronograph_core::rdf::{self, Dataset, Format, Graphs, ParseOptions, Quad, RdfView};
use chronograph_core::shacl::{Path, Shapes, ShapesGraph, ValidationResult, Validator};
use chronograph_core::{Error, Graph, Snapshot, UpdateMode, UpdatePolicy, Value};
use common::{ONE_IN, small_stack};

const EX: &str = "http://example.org/";
const SH: &str = "http://www.w3.org/ns/shacl#";
const PREFIXES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
";

fn shapes(ttl: &str) -> Shapes {
    Shapes::parse(&format!("{PREFIXES}{ttl}"), Format::Turtle, None).expect("shapes")
}

fn load(g: &mut Graph, ttl: &str) {
    rdf::load_into(
        g,
        &format!("{PREFIXES}{ttl}"),
        Format::Turtle,
        &ParseOptions::default(),
    )
    .expect("data");
}

fn ex(local: &str) -> String {
    format!("{EX}{local}")
}

fn sh(local: &str) -> String {
    format!("{SH}{local}")
}

/// `(focus, component local name, value)` triples of a validator's results.
fn summary(v: &Validator) -> Vec<(String, String, Option<String>)> {
    v.results()
        .iter()
        .map(|r| {
            (
                r.focus_node().to_string(),
                r.constraint_component()
                    .strip_prefix(SH)
                    .unwrap_or("?")
                    .to_string(),
                r.value().map(str::to_string),
            )
        })
        .collect()
}

fn check_equal_to_fresh(v: &Validator, what: &str) {
    let fresh = Validator::build_on(v.snapshot(), v.graphs(), v.shapes(), v.policy())
        .expect("fresh validation");
    assert_eq!(
        v.results(),
        fresh.results(),
        "{what}: incremental results differ ({:?})",
        v.stats()
    );
    assert_eq!(v.focus_node_count(), fresh.focus_node_count(), "{what}");
    assert_eq!(v.conforms(), fresh.conforms(), "{what}");
    assert_eq!(v.result_count(), fresh.result_count(), "{what}");
    let counts = v.focus_node_counts();
    assert_eq!(counts, fresh.focus_node_counts(), "{what}");
    assert!(
        counts
            .iter()
            .map(|(s, _)| s)
            .eq(&v.shapes().targeted_shapes())
    );
    assert_eq!(
        counts.iter().map(|(_, n)| n).sum::<u64>(),
        v.focus_node_count()
    );
    let mut severities: BTreeMap<_, u64> = BTreeMap::new();
    for r in v.results().iter() {
        *severities.entry(r.severity().into()).or_default() += 1;
    }
    assert_eq!(v.severity_counts(), &severities, "{what}");
}

/// `changes` between two versions, both ways, against a count of the results of both. Returns the
/// numbers of results that `b` has gained and lost.
fn check_changes(a: &Validator, b: &Validator, what: &str) -> (u64, u64) {
    let mut change: BTreeMap<ValidationResult, i64> = BTreeMap::new();
    for r in b.results().iter() {
        *change.entry(r.clone()).or_default() += 1;
    }
    for r in a.results().iter() {
        *change.entry(r.clone()).or_default() -= 1;
    }
    let more = |sign: i64| -> Vec<ValidationResult> {
        let times = |(r, n): (&ValidationResult, &i64)| {
            std::iter::repeat_n(r.clone(), (n * sign).max(0) as usize)
        };
        change.iter().flat_map(times).collect()
    };
    let (gained, lost) = (more(1), more(-1));
    for (old, new, added, removed) in [(a, b, &gained, &lost), (b, a, &lost, &gained)] {
        let feed = old.changes(new).unwrap();
        assert_eq!((&feed.added, &feed.removed), (added, removed), "{what}");
        assert_eq!(feed.version_id, new.version_id());
    }
    (gained.len() as u64, lost.len() as u64)
}

/// The counters of an update against the results that changed.
fn check_counters(before: &Validator, after: &Validator, what: &str) {
    let st = after.stats();
    assert_eq!(
        (st.inserted_results, st.removed_results),
        check_changes(before, after, what),
        "{what}: {st:?}"
    );
}

const RICH: &str = r#"
ex:PersonShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:maxCount 1 ; sh:datatype xsd:string ;
                sh:pattern "^[A-Z]" ; sh:minLength 2 ; sh:message "a name"@en ] ;
  sh:property [ sh:path ex:age ; sh:datatype xsd:integer ; sh:minInclusive 0 ;
                sh:maxExclusive 150 ] ;
  sh:property [ sh:path ex:knows ; sh:class ex:Person ; sh:nodeKind sh:IRI ] ;
  sh:property [ sh:path ( ex:knows ex:name ) ; sh:maxCount 3 ] ;
  sh:property [ sh:path [ sh:inversePath ex:knows ] ; sh:maxCount 2 ; sh:severity sh:Warning ] ;
  sh:property [ sh:path [ sh:oneOrMorePath ex:parent ] ; sh:disjoint ex:knows ] ;
  sh:property [ sh:path [ sh:alternativePath ( ex:name ex:nick ) ] ; sh:maxLength 6 ] ;
  sh:property [ sh:path ex:label ; sh:languageIn ( "en" ) ; sh:uniqueLang true ] ;
  sh:property [ sh:path ex:start ; sh:lessThan ex:end ; sh:lessThanOrEquals ex:end ] ;
  sh:property [ sh:path ex:likes ; sh:equals ex:friend ] ;
  sh:property ex:WorksForCompany , ex:WorksForThing ;
  sh:property [ sh:path [ sh:zeroOrMorePath ex:knows ] ; sh:node ex:NamedShape ] ;
  sh:property [ sh:path [ sh:zeroOrOnePath ex:parent ] ; sh:not [ sh:class ex:Company ] ] ;
  sh:or ( [ sh:path ex:email ; sh:minCount 1 ] [ sh:path ex:nick ; sh:minCount 1 ] ) ;
  sh:xone ( [ sh:class ex:Student ] [ sh:path ex:age ; sh:minCount 1 ] ) .

ex:WorksForCompany sh:path ex:worksFor ;
  sh:qualifiedValueShape [ sh:class ex:Company ] ; sh:qualifiedMinCount 1 ;
  sh:qualifiedValueShapesDisjoint true .
ex:WorksForThing sh:path ex:worksFor ;
  sh:qualifiedValueShape [ sh:class ex:Thing ] ; sh:qualifiedMaxCount 1 ;
  sh:qualifiedValueShapesDisjoint true .

ex:NamedShape a sh:NodeShape ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .

ex:CompanyShape a sh:NodeShape ;
  sh:targetSubjectsOf ex:employs ;
  sh:closed true ; sh:ignoredProperties ( rdf:type ) ;
  sh:property [ sh:path ex:employs ; sh:class ex:Person ] ;
  sh:property [ sh:path ex:label ] .

ex:EmployeeShape a sh:NodeShape ;
  sh:targetObjectsOf ex:employs ;
  sh:property [ sh:path ex:age ; sh:minCount 1 ; sh:severity sh:Info ] .

ex:TagShape a sh:NodeShape ;
  sh:targetNode ex:p0 , "lit" ;
  sh:property [ sh:path ex:tag ; sh:in ( "a" "b" ) ; sh:hasValue "a" ] ;
  sh:and ( [ sh:nodeKind sh:BlankNodeOrIRI ] [ sh:not [ sh:datatype xsd:string ] ] ) .

ex:Student a rdfs:Class , sh:NodeShape ;
  sh:property [ sh:path ex:school ; sh:minCount 1 ] .

ex:Off a sh:NodeShape ; sh:targetClass ex:Person ; sh:deactivated true ;
  sh:property [ sh:path ex:name ; sh:maxCount 0 ] .
"#;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

type Triple = (String, String, String);

/// The pool of triples random histories add and remove.
fn pool() -> Vec<Triple> {
    let people: Vec<String> = (0..6).map(|i| ex(&format!("p{i}"))).collect();
    let companies = [ex("c0"), ex("c1")];
    let literal = |s: &str| s.to_string();
    let mut out = Vec::new();
    let types = ["Person", "Student", "Company", "Thing"];
    for p in people.iter().chain(&companies) {
        for t in types {
            out.push((p.clone(), rdf::RDF_TYPE.to_string(), ex(t)));
        }
    }
    let names = [
        "\"Ann\"",
        "\"bob\"",
        "\"C\"",
        "\"Dorothea\"",
        "\"Eve\"@en",
        "\"42\"^^<http://www.w3.org/2001/XMLSchema#integer>",
    ];
    let ages = [
        "\"30\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "\"-1\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "\"200\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "\"x\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "\"7.5\"^^<http://www.w3.org/2001/XMLSchema#decimal>",
    ];
    let labels = ["\"hi\"@en", "\"ho\"@en", "\"salut\"@fr", "\"plain\""];
    let numbers = [
        "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "\"5\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "\"a\"",
    ];
    for (i, p) in people.iter().enumerate() {
        for n in names {
            out.push((p.clone(), ex("name"), literal(n)));
        }
        out.push((p.clone(), ex("nick"), literal("\"Nicknamed\"")));
        for a in ages {
            out.push((p.clone(), ex("age"), literal(a)));
        }
        for l in labels {
            out.push((p.clone(), ex("label"), literal(l)));
        }
        for q in &people {
            out.push((p.clone(), ex("knows"), q.clone()));
            if q != p {
                out.push((p.clone(), ex("parent"), q.clone()));
            }
        }
        out.push((p.clone(), ex("knows"), literal("\"someone\"")));
        for n in numbers {
            out.push((p.clone(), ex("start"), literal(n)));
            out.push((p.clone(), ex("end"), literal(n)));
        }
        for q in people.iter().take(3) {
            out.push((p.clone(), ex("likes"), q.clone()));
            out.push((p.clone(), ex("friend"), q.clone()));
        }
        for c in &companies {
            out.push((p.clone(), ex("worksFor"), c.clone()));
            out.push((c.clone(), ex("employs"), p.clone()));
        }
        out.push((p.clone(), ex("email"), literal("\"x@example.org\"")));
        out.push((p.clone(), ex("school"), ex("s")));
        out.push((
            p.clone(),
            ex("tag"),
            literal(["\"a\"", "\"b\"", "\"c\""][i % 3]),
        ));
    }
    for c in &companies {
        out.push((c.clone(), ex("label"), literal("\"ACME\"")));
        out.push((c.clone(), ex("founded"), literal("\"1999\"")));
    }
    out.push((ex("p0"), ex("tag"), literal("\"a\"")));
    out.push((
        ex("Student"),
        rdf::RDF_TYPE.to_string(),
        "http://www.w3.org/2000/01/rdf-schema#Class".into(),
    ));
    out.push((
        ex("Student"),
        "http://www.w3.org/2000/01/rdf-schema#subClassOf".into(),
        ex("Person"),
    ));
    out.push((
        ex("Company"),
        "http://www.w3.org/2000/01/rdf-schema#subClassOf".into(),
        ex("Thing"),
    ));
    out
}

fn ntriples(model: &BTreeSet<Triple>) -> String {
    let term = |t: &str| {
        if t.starts_with('"') || t.starts_with("_:") {
            t.to_string()
        } else {
            format!("<{t}>")
        }
    };
    model
        .iter()
        .map(|(s, p, o)| format!("{} <{p}> {} .\n", term(s), term(o)))
        .collect()
}

fn commit(parent: &Snapshot, model: &BTreeSet<Triple>, message: &str) -> Snapshot {
    let mut g = parent.branch();
    rdf::load_into(
        &mut g,
        &ntriples(model),
        Format::NTriples,
        &ParseOptions::default(),
    )
    .expect("load");
    g.commit(message)
}

#[test]
fn random_histories_match_fresh_validation() {
    let shapes = shapes(RICH);
    let pool = pool();
    let mut rng = Rng(0x5EED_5EED_1234_5678);
    let (mut incremental, mut rebuilds, mut versions, mut changes) = (0, 0, 0, 0);
    let mut reasons: BTreeSet<String> = BTreeSet::new();
    for history in 0..24 {
        let root = Graph::new_multi(true).commit("empty");
        let mut models: Vec<BTreeSet<Triple>> = vec![BTreeSet::new()];
        let mut snapshots = vec![root.clone()];
        let policies = [UpdatePolicy::Dynamic, UpdatePolicy::Conservative];
        let mut validators: Vec<[Validator; 2]> =
            vec![policies.map(|p| Validator::build_with(&root, &shapes, p, None).expect("build"))];
        for step in 0..30 {
            let parent = if rng.below(4) == 0 {
                rng.below(snapshots.len())
            } else {
                snapshots.len() - 1
            };
            let mut model = models[parent].clone();
            let edits = 1 + rng.below(if step < 5 { 25 } else { 4 });
            for _ in 0..edits {
                let t = &pool[rng.below(pool.len())];
                if !model.remove(t) {
                    model.insert(t.clone());
                }
            }
            let snap = commit(&snapshots[parent], &model, &format!("{history}.{step}"));
            let changed =
                |from: &BTreeSet<Triple>| from.symmetric_difference(&model).count() as u64;
            let mut next = Vec::new();
            for v in &validators[parent] {
                let moved = v.at(&snap).expect("at");
                let what = format!("history {history} step {step}");
                check_equal_to_fresh(&moved, &what);
                check_counters(v, &moved, &what);
                assert_eq!(moved.stats().changed_triples, changed(&models[parent]));
                match moved.mode() {
                    UpdateMode::Incremental => incremental += 1,
                    UpdateMode::Rebuild => {
                        rebuilds += 1;
                        reasons.insert(
                            moved.stats().reason.clone().unwrap_or_default()[..20].to_string(),
                        );
                    }
                    UpdateMode::Build => unreachable!("moved validators are never builds"),
                }
                next.push(moved);
            }
            // A jump from the root of the history.
            let jumped = validators[0][0].at(&snap).expect("jump");
            check_equal_to_fresh(
                &jumped,
                &format!("history {history} step {step} from the root"),
            );
            assert_eq!(jumped.stats().changed_triples, changed(&models[0]));
            // Any other version: an ancestor, a sibling, a cousin.
            let [old, _] = &validators[rng.below(validators.len())];
            for v in next.iter().chain([&jumped]) {
                let (gained, lost) = check_changes(old, v, "any two versions");
                changes += gained + lost;
            }
            versions += 1;
            models.push(model);
            snapshots.push(snap);
            validators.push([next[0].clone(), next[1].clone()]);
        }
    }
    println!(
        "{versions} versions: {incremental} incremental updates, {rebuilds} rebuilds ({reasons:?})"
    );
    assert_eq!(versions, 720);
    assert!(incremental > 800, "{incremental} incremental updates");
    assert!(rebuilds > 20, "{rebuilds} rebuilds");
    assert!(changes > 5_000, "{changes} changed results");
}

const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const OWL: &str = "http://www.w3.org/2002/07/owl#";

/// Axioms that give the data of [`pool`] more types and more triples, some under OWL 2 RL only.
fn axioms() -> Vec<Triple> {
    let (rdfs, owl) = (
        |p: &str| format!("{RDFS}{p}"),
        |p: &str| format!("{OWL}{p}"),
    );
    let typed = |x: &str, class: &str| (ex(x), rdf::RDF_TYPE.to_string(), owl(class));
    vec![
        (ex("Student"), rdfs("subClassOf"), ex("Person")),
        (ex("Company"), rdfs("subClassOf"), ex("Thing")),
        (ex("Person"), rdfs("subClassOf"), ex("Thing")),
        (ex("worksFor"), rdfs("domain"), ex("Person")),
        (ex("worksFor"), rdfs("range"), ex("Company")),
        (ex("school"), rdfs("domain"), ex("Student")),
        // Also of a literal, which is no person all the same: that triple is no RDF.
        (ex("knows"), rdfs("range"), ex("Person")),
        (ex("friend"), rdfs("subPropertyOf"), ex("knows")),
        (ex("nick"), rdfs("subPropertyOf"), ex("label")),
        (ex("Human"), owl("equivalentClass"), ex("Person")),
        (ex("p1"), rdf::RDF_TYPE.to_string(), ex("Human")),
        (ex("employs"), owl("inverseOf"), ex("worksFor")),
        (ex("likes"), owl("equivalentProperty"), ex("friend")),
        (ex("p0"), owl("sameAs"), ex("p5")),
        typed("parent", "TransitiveProperty"),
        typed("friend", "SymmetricProperty"),
        typed("email", "InverseFunctionalProperty"),
    ]
}

/// The validation of a reasoner's entailments against one of the snapshot that has them written
/// down, and against one that starts from a new reasoner.
fn check_equal_to_materialized(v: &Validator, what: &str) {
    let r = v.reasoner().expect("a validation of entailments");
    assert_eq!(r.version_id(), v.version_id());
    // Next to what the reasoner reads, in the same graph if it is one.
    let written = if r.graphs().iter().count() == 1 {
        let closed = r.materialize("closure").unwrap();
        Validator::build_on(&closed, r.graphs(), v.shapes(), v.policy())
    } else {
        let closure = Some("urn:closure");
        let closed = r.materialize_into(closure, "closure").unwrap();
        let graphs = Graphs::union(r.graphs().iter().chain([closure])).unwrap();
        Validator::build_on(&closed, &graphs, v.shapes(), v.policy())
    };
    let options = DatalogOptions::new();
    let again = Reasoner::build_on(v.snapshot(), r.graphs(), r.profile(), options).unwrap();
    let again = Validator::from_reasoner(&again, v.shapes(), v.policy());
    for other in [written, again] {
        let other = other.expect("fresh validation");
        assert_eq!(v.results(), other.results(), "{what}: {:?}", v.stats());
        assert_eq!(v.focus_node_count(), other.focus_node_count(), "{what}");
        assert_eq!(v.conforms(), other.conforms(), "{what}");
    }
}

/// Validators of entailments along random histories of data and axioms, each moved under both
/// policies from its parent and from the root, by the snapshot and by a reasoner that moved first.
#[test]
fn validations_of_entailments_equal_those_of_materialized_snapshots() {
    // With a query, which reads what is entailed as well.
    let query = "ex:Q sh:targetClass ex:Person ; sh:sparql [ sh:select \"\"\"
        PREFIX ex: <http://example.org/> SELECT $this ?value { $this ex:knows ?value
        FILTER NOT EXISTS { ?value a ex:Person ; ex:knows ?other } }\"\"\" ] .";
    let shapes = shapes(&format!("{RICH} {query}"));
    let (pool, axioms) = (pool(), axioms());
    let mut rng = Rng(0x0452_1DEA_5EED_7777);
    let (mut incremental, mut rebuilds, mut entailed, mut changes) = (0, 0, 0, 0);
    let policies = [UpdatePolicy::Dynamic, UpdatePolicy::Conservative];
    for history in 0..6 {
        let profile = [Profile::OwlRl, Profile::Rdfs][history % 2];
        let mut models: Vec<BTreeSet<Triple>> = vec![axioms.iter().cloned().collect()];
        let root = commit(&Graph::new_multi(true).commit(""), &models[0], "axioms");
        let mut versions: Vec<[Validator; 2]> = vec![policies.map(|p| {
            let options = DatalogOptions::new().with_policy(p);
            let r = Reasoner::build_with(&root, profile, options).unwrap();
            Validator::from_reasoner(&r, &shapes, p).unwrap()
        })];
        for step in 0..16 {
            let parent = match rng.below(4) {
                0 => rng.below(versions.len()),
                _ => versions.len() - 1,
            };
            let mut model = models[parent].clone();
            for _ in 0..1 + rng.below(if step < 3 { 30 } else { 4 }) {
                let from = if rng.below(8) == 0 { &axioms } else { &pool };
                let t = &from[rng.below(from.len())];
                if !model.remove(t) {
                    model.insert(t.clone());
                }
            }
            let what = format!("{profile:?} history {history} step {step}");
            let snapshot = commit(versions[parent][0].snapshot(), &model, &what);
            let next = [0, 1].map(|i| {
                let before = &versions[parent][i];
                let moved = before.at(&snapshot).unwrap();
                check_equal_to_materialized(&moved, &what);
                check_counters(before, &moved, &what);
                // The changed triples are those that the reasoner reports.
                let (old, new) = (before.reasoner().unwrap(), moved.reasoner().unwrap());
                let feed = old.changes(new).unwrap();
                let changed = (feed.added.triples.len() + feed.removed.triples.len()) as u64;
                assert_eq!(moved.stats().changed_triples, changed, "{what}");
                assert_eq!(new.policy(), old.policy());
                let given = before.at_reasoner(&old.at(&snapshot).unwrap()).unwrap();
                assert_eq!(given.results(), moved.results(), "{what}");
                assert_eq!(given.stats(), moved.stats(), "{what}");
                entailed += changed;
                match moved.mode() {
                    UpdateMode::Incremental => incremental += 1,
                    _ => rebuilds += 1,
                }
                moved
            });
            assert_eq!(next[0].results(), next[1].results(), "{what}");
            let [first, _] = &versions[0];
            check_equal_to_materialized(&first.at(&snapshot).unwrap(), "from the root");
            let other = &versions[rng.below(versions.len())][step % 2];
            let (gained, lost) = check_changes(other, &next[0], "any two versions");
            changes += gained + lost;
            models.push(model);
            versions.push(next);
        }
    }
    println!("{incremental} incremental updates, {rebuilds} rebuilds, {entailed} changed triples");
    assert!(incremental > 100, "{incremental} incremental updates");
    assert!(rebuilds > 20, "{rebuilds} rebuilds");
    assert!(entailed > 1_000 && changes > 1_000, "{entailed}, {changes}");
}

/// What follows from an axiom alone is validated like what is asserted, and a validator of the
/// asserted triples does not see it.
#[test]
fn every_kind_of_axiom_reaches_the_shapes() {
    let person = shapes(
        "ex:Named sh:targetClass ex:Person ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .",
    );
    let class = shapes("ex:S sh:targetNode ex:a ; sh:property [ sh:path ex:p ; sh:class ex:C ] .");
    let path = shapes("ex:S sh:targetNode ex:a ; sh:property [ sh:path ex:q ; sh:maxCount 1 ] .");
    let owl = [Profile::OwlRl].as_slice();
    let both = [Profile::Rdfs, Profile::OwlRl].as_slice();
    // Shapes, axioms, data, how many results the entailments have, and the profiles that have them.
    for (shapes, axioms, data, results, profiles) in [
        (
            &person,
            "ex:Human owl:equivalentClass ex:Person .",
            "ex:a a ex:Human .",
            1,
            owl,
        ),
        (
            &person,
            "ex:teaches rdfs:domain ex:Person .",
            "ex:a ex:teaches ex:b .",
            1,
            both,
        ),
        (
            &person,
            "ex:teaches rdfs:range ex:Person .",
            "ex:a ex:teaches ex:b .",
            1,
            both,
        ),
        (
            &person,
            "ex:teaches rdfs:domain ex:Person ; owl:inverseOf ex:taughtBy .",
            "ex:a ex:taughtBy ex:b .",
            1,
            owl,
        ),
        (
            &person,
            "ex:Parent owl:onProperty ex:child ; owl:someValuesFrom owl:Thing ;
                 rdfs:subClassOf ex:Person .",
            "ex:a ex:child ex:b . ex:b a owl:Thing .",
            1,
            owl,
        ),
        // The value is an instance by its range, so there is a result without the axiom.
        (
            &class,
            "ex:p rdfs:range ex:C .",
            "ex:a ex:p ex:b .",
            0,
            both,
        ),
        (
            &path,
            "ex:q a owl:TransitiveProperty .",
            "ex:a ex:q ex:b . ex:b ex:q ex:c .",
            1,
            owl,
        ),
        (
            &path,
            "ex:r rdfs:subPropertyOf ex:q .",
            "ex:a ex:q ex:b ; ex:r ex:c .",
            1,
            both,
        ),
        (
            &path,
            "ex:q owl:propertyChainAxiom ( ex:r ex:r ) .",
            "ex:a ex:r ex:b ; ex:q ex:a . ex:b ex:r ex:c .",
            1,
            owl,
        ),
    ] {
        let mut g = Graph::new_multi(true);
        load(&mut g, data);
        let plain = g.commit("the data");
        load(&mut g, &format!("{axioms} {data}"));
        let whole = g.commit("the axiom");
        let asserted = Validator::build(&whole, shapes).unwrap();
        let without = 1 - results;
        assert_eq!(asserted.result_count(), without, "{axioms}");
        for profile in [Profile::Rdfs, Profile::OwlRl] {
            let expected = if profiles.contains(&profile) {
                results
            } else {
                without
            };
            let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
            let r = Reasoner::build_with(&plain, profile, options).unwrap();
            let v = Validator::from_reasoner(&r, shapes, UpdatePolicy::Dynamic).unwrap();
            assert_eq!(v.result_count(), without, "{data}");
            let moved = v.at(&whole).unwrap();
            assert_eq!(moved.result_count(), expected, "{profile:?}: {axioms}");
            assert_eq!(moved.mode(), UpdateMode::Incremental, "{axioms}");
            check_equal_to_materialized(&moved, axioms);
            // And back: the entailments go with their axiom.
            let mut back = whole.branch();
            load(&mut back, data);
            let gone = moved.at(&back.commit("without the axiom")).unwrap();
            assert_eq!(gone.result_count(), without, "{profile:?}: {axioms}");
            assert_eq!(gone.mode(), UpdateMode::Incremental, "{axioms}");
        }
    }
}

/// An update looks at the focus nodes that the changed entailments concern and at no others, also
/// when an axiom changes the types of every node.
#[test]
fn updates_of_entailed_validations_follow_the_changed_entailments() {
    let shapes = shapes(
        "ex:S sh:targetClass ex:Person ; sh:property [ sh:path ex:name ; sh:minCount 1 ] ;
             sh:property [ sh:path ex:knows ; sh:class ex:Person ] .",
    );
    let person = |i: usize| format!("ex:n{i} ex:teaches ex:s{i} ; ex:knows ex:n{} . ", i / 2);
    let people: String = (0..2_000).map(person).collect();
    let axioms = "ex:teaches rdfs:domain ex:Person .";
    let mut g = Graph::new_multi(true);
    load(&mut g, &format!("{axioms} {people}"));
    let dynamic = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
    for profile in [Profile::Rdfs, Profile::OwlRl] {
        let base = Reasoner::build_with(&g.commit("base"), profile, dynamic).unwrap();
        let base = Validator::from_reasoner(&base, &shapes, UpdatePolicy::Dynamic).unwrap();
        assert_eq!(
            (base.focus_node_count(), base.result_count()),
            (2_000, 2_000)
        );
        let update = |ttl: &str| {
            let mut w = base.snapshot().branch();
            load(&mut w, ttl);
            let moved = base.at(&w.commit("update")).unwrap();
            assert_eq!(moved.mode(), UpdateMode::Incremental, "{:?}", moved.stats());
            check_equal_to_materialized(&moved, "large");
            moved.stats().clone()
        };
        // A name: one focus node reads it.
        let named = update(&format!("{axioms} {people} ex:n1999 ex:name \"N\" ."));
        assert_eq!((named.affected_focus_nodes, named.removed_results), (1, 1));
        assert!(named.work < 100, "{named:?}");
        // A teacher without students is no person any more, nor for the one who knows them.
        let retired = update(
            &format!("{axioms} {people}").replace("ex:n999 ex:teaches ex:s999 ;", "ex:n999"),
        );
        assert_eq!((retired.inserted_results, retired.removed_results), (2, 1));
        assert!(retired.affected_focus_nodes <= 4, "{retired:?}");
        assert!(retired.work < 200, "{retired:?}");
        // Everybody gets a type that no shape asks for.
        let more = update(&format!(
            "{axioms} ex:teaches rdfs:domain ex:Teacher . {people}"
        ));
        assert!(more.changed_triples >= 2_000, "{more:?}");
        assert_eq!((more.affected_focus_nodes, more.search_steps), (0, 0));
    }
}

/// The conservative policy, the graphs of a dataset, and the errors for what is no version of the
/// same validation.
#[test]
fn entailed_validations_follow_their_reasoner() {
    let shapes =
        shapes("ex:S sh:targetClass ex:Person ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .");
    let trig = |data: &str| {
        format!(
            "{PREFIXES} <urn:onto> {{ ex:teaches rdfs:domain ex:Person . }} <urn:data> {{ {data} }}
             ex:z ex:teaches ex:y ."
        )
    };
    let mut g = Graph::new_multi(true);
    let mut version = |data: &str| {
        rdf::load_into(&mut g, &trig(data), Format::TriG, &ParseOptions::default()).unwrap();
        g.commit(data)
    };
    let first = version("ex:a ex:teaches ex:b .");
    let second = version("ex:a ex:teaches ex:b ; ex:name \"A\" . ex:c ex:teaches ex:b .");
    let third = version("ex:c ex:teaches ex:b .");
    let graphs = Graphs::union([Some("urn:onto"), Some("urn:data")]).unwrap();
    let reasoner = |s: &Snapshot, graphs: &Graphs, profile| {
        Reasoner::build_on(s, graphs, profile, DatalogOptions::new()).unwrap()
    };
    let r = reasoner(&first, &graphs, Profile::OwlRl);
    let v = Validator::from_reasoner(&r, &shapes, UpdatePolicy::Conservative).unwrap();
    assert_eq!((v.graphs(), v.result_count()), (&graphs, 1)); // not for ex:z
    let grown = v.at(&second).unwrap();
    assert_eq!(
        (grown.mode(), grown.result_count()),
        (UpdateMode::Incremental, 1)
    );
    check_equal_to_materialized(&grown, "union");
    let shrunk = grown.at(&third).unwrap();
    let reason = shrunk.stats().reason.clone().unwrap();
    assert!(
        reason.contains("is not entailed any more in version"),
        "{reason}"
    );
    check_equal_to_materialized(&shrunk, "union");
    // The validator's policy does not depend on the reasoner's, which rebuilds here.
    let kept = grown.with_policy(UpdatePolicy::Dynamic).at(&third).unwrap();
    assert_eq!(kept.mode(), UpdateMode::Incremental);
    assert_eq!(kept.reasoner().unwrap().mode(), UpdateMode::Rebuild);
    assert_eq!(kept.results(), shrunk.results());
    // At its own version the validator takes over the given reasoner, and nothing else changes.
    let same = v
        .at_reasoner(&r.with_policy(UpdatePolicy::Dynamic))
        .unwrap();
    assert_eq!((same.results(), same.stats()), (v.results(), v.stats()));
    let moved = same.at(&second).unwrap().at(&third).unwrap();
    assert_eq!(moved.reasoner().unwrap().mode(), UpdateMode::Incremental);

    let mismatch = |result: Result<Validator, Error>| match result.map(|v| v.result_count()) {
        Err(Error::IndexMismatch(why)) => why,
        other => panic!("{other:?}"),
    };
    let asserted = Validator::build_on(&first, &graphs, &shapes, UpdatePolicy::Dynamic).unwrap();
    assert!(asserted.reasoner().is_none());
    for (v, target, why) in [
        (
            &asserted,
            reasoner(&second, &graphs, Profile::OwlRl),
            "only one of them",
        ),
        (
            &v,
            reasoner(&second, &graphs, Profile::Rdfs),
            "different profiles",
        ),
        (
            &v,
            reasoner(&second, &Graphs::default(), Profile::OwlRl),
            "different graphs",
        ),
        (
            &v,
            reasoner(&first, &graphs, Profile::Rdfs),
            "different profiles",
        ),
    ] {
        let found = mismatch(v.at_reasoner(&target));
        assert!(found.contains(why), "{found}");
    }
    let mixed = asserted.changes(&v).unwrap_err();
    assert!(matches!(mixed, Error::IndexMismatch(_)), "{mixed}");
    let rdfs = reasoner(&first, &graphs, Profile::Rdfs);
    let rdfs = Validator::from_reasoner(&rdfs, &shapes, UpdatePolicy::Dynamic).unwrap();
    assert!(matches!(
        v.changes(&rdfs).unwrap_err(),
        Error::IndexMismatch(_)
    ));
    let back = grown.at_reasoner(&r).map(|_| ()).unwrap_err();
    assert!(matches!(back, Error::NotDescendant { .. }), "{back}");
    let other = reasoner(&Graph::new_multi(true).commit(""), &graphs, Profile::OwlRl);
    let other = v.at_reasoner(&other).map(|_| ()).unwrap_err();
    assert!(matches!(other, Error::UnrelatedLineage), "{other}");
}

#[test]
fn change_feeds_list_the_results_that_are_new_and_those_that_are_resolved() {
    // A bound that is no number and an expression: shapes compiled twice are the same shapes.
    let text = "ex:S sh:targetClass ex:P ;
        sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:pattern \"^[A-Z]\" ] ;
        sh:property [ sh:path ex:age ; sh:minInclusive 0 ;
                      sh:maxInclusive \"NaN\"^^xsd:double ] .";
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:a a ex:P . ex:b a ex:P ; ex:name \"B\" .");
    let base = Validator::build(&g.commit("base"), &shapes(text)).unwrap();
    load(
        &mut g,
        "ex:a a ex:P ; ex:name \"A\" . ex:b a ex:P ; ex:name \"b\" .",
    );
    let fixed = base.at(&g.commit("a named, b renamed")).unwrap();
    let results = |changes: &[ValidationResult]| -> Vec<(String, String)> {
        let short = |c: &str| c.strip_prefix(SH).unwrap().to_string();
        let row = |r: &ValidationResult| (r.focus_node().into(), short(r.constraint_component()));
        changes.iter().map(row).collect()
    };
    let feed = base.changes(&fixed).unwrap();
    assert_eq!(
        results(&feed.added),
        [(ex("b"), "PatternConstraintComponent".into())]
    );
    assert_eq!(
        results(&feed.removed),
        [(ex("a"), "MinCountConstraintComponent".into())]
    );
    let mut other = base.snapshot().branch();
    load(
        &mut other,
        "ex:c a ex:P . ex:a a ex:P . ex:b a ex:P ; ex:name \"B\" .",
    );
    let sibling = Validator::build(&other.commit("c without a name"), &shapes(text)).unwrap();
    let feed = fixed.changes(&sibling).unwrap();
    let missing = "MinCountConstraintComponent";
    assert_eq!(
        results(&feed.added),
        [(ex("a"), missing.into()), (ex("c"), missing.into())]
    );
    assert_eq!(
        results(&feed.removed),
        [(ex("b"), "PatternConstraintComponent".into())]
    );
    // Other shapes, another data graph, another lineage.
    let mismatch = |v: Validator| match base.changes(&v).unwrap_err() {
        Error::IndexMismatch(why) => why,
        e => panic!("{e}"),
    };
    for (old, new) in [
        ("\"^[A-Z]\"", "\"^[A-Z]+\""),
        ("minInclusive 0", "minInclusive 1"),
        ("ex:S", "ex:T"),
    ] {
        let v = Validator::build(base.snapshot(), &shapes(&text.replace(old, new))).unwrap();
        assert!(mismatch(v).contains("shapes"), "{new}");
    }
    let policy = UpdatePolicy::Conservative;
    let named = Validator::build_with(base.snapshot(), base.shapes(), policy, Some(&ex("g")));
    assert!(mismatch(named.unwrap()).contains("graphs"));
    let foreign = Graph::new_multi(true).commit("");
    let foreign = Validator::build(&foreign, base.shapes()).unwrap();
    assert!(matches!(
        base.changes(&foreign),
        Err(Error::UnrelatedLineage)
    ));
}

#[test]
fn changes_deep_in_paths_revalidate_their_focus_nodes() {
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetNode ex:a ;
           sh:property [ sh:path ( ex:p [ sh:inversePath ex:q ] [ sh:zeroOrMorePath ex:r ] ) ;
                         sh:class ex:C ] .",
    );
    let mut g = Graph::new_multi(true);
    load(
        &mut g,
        "ex:a ex:p ex:b . ex:c ex:q ex:b . ex:c ex:r ex:d . ex:c a ex:C . ex:d a ex:C .",
    );
    let v1 = Validator::build_with(&g.commit("v1"), &s, UpdatePolicy::Dynamic, None).unwrap();
    assert!(v1.conforms());
    // Two steps through an inverse and a closure away from the focus node.
    load(
        &mut g,
        "ex:a ex:p ex:b . ex:c ex:q ex:b . ex:c ex:r ex:d . ex:c a ex:C . ex:d ex:r ex:e .",
    );
    let v2 = v1.at(&g.commit("v2")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    assert_eq!(
        summary(&v2),
        vec![
            (ex("a"), "ClassConstraintComponent".into(), Some(ex("d"))),
            (ex("a"), "ClassConstraintComponent".into(), Some(ex("e"))),
        ]
    );
    assert_eq!(v2.stats().affected_focus_nodes, 1);
    check_equal_to_fresh(&v2, "deep path");
    // Breaking the path in the middle removes the results.
    load(
        &mut g,
        "ex:a ex:p ex:b . ex:c ex:r ex:d . ex:c a ex:C . ex:d ex:r ex:e .",
    );
    let v3 = v2.at(&g.commit("v3")).unwrap();
    assert!(v3.conforms());
    check_equal_to_fresh(&v3, "broken path");
}

#[test]
fn nested_shapes_are_followed_through_references() {
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetClass ex:Order ;
           sh:property [ sh:path ex:customer ; sh:node ex:Customer ] .
         ex:Customer a sh:NodeShape ;
           sh:property [ sh:path ex:address ; sh:node ex:Address ] .
         ex:Address a sh:NodeShape ; sh:property [ sh:path ex:city ; sh:minCount 1 ] .",
    );
    let mut g = Graph::new_multi(true);
    load(
        &mut g,
        "ex:o1 a ex:Order ; ex:customer ex:k . ex:o2 a ex:Order ; ex:customer ex:k .
                  ex:o3 a ex:Order . ex:k ex:address ex:ad . ex:ad ex:city \"Kyoto\" .",
    );
    let v1 = Validator::build_with(&g.commit("v1"), &s, UpdatePolicy::Dynamic, None).unwrap();
    assert!(v1.conforms());
    load(
        &mut g,
        "ex:o1 a ex:Order ; ex:customer ex:k . ex:o2 a ex:Order ; ex:customer ex:k .
                  ex:o3 a ex:Order . ex:k ex:address ex:ad .",
    );
    let v2 = v1.at(&g.commit("v2")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    assert_eq!(
        summary(&v2),
        vec![
            (ex("o1"), "NodeConstraintComponent".into(), Some(ex("k"))),
            (ex("o2"), "NodeConstraintComponent".into(), Some(ex("k"))),
        ]
    );
    // Only the two orders that reach the address were validated again.
    assert_eq!(v2.stats().affected_focus_nodes, 2);
    assert_eq!(v2.stats().validated_focus_nodes, 2);
    check_equal_to_fresh(&v2, "nested");
}

#[test]
fn shapes_that_require_entailments_are_refused_without_them() {
    let shape = "ex:S sh:targetClass ex:Person ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .";
    let requiring = |regimes: &str| shapes(&format!("ex:shapes sh:entailment {regimes} . {shape}"));
    let mut g = Graph::new_multi(true);
    load(
        &mut g,
        "ex:teaches rdfs:domain ex:Person . ex:ann ex:teaches ex:logic .",
    );
    let data = g.commit("v1");
    let rdfs = "<http://www.w3.org/ns/entailment/RDFS>";
    let direct = "<http://www.w3.org/ns/entailment/OWL-Direct>";
    // What the shapes require, and whether a reasoner gives that.
    for (regimes, given) in [
        (rdfs.to_string(), true),
        (direct.to_string(), false),
        ("ex:unknown".to_string(), false),
        (format!("{rdfs} , {direct}"), false),
    ] {
        let s = requiring(&regimes);
        let e = Validator::build(&data, &s).unwrap_err().to_string();
        assert!(e.contains("sh:entailment"), "{e}");
        assert_eq!(e.contains("ontology.reasoner"), given, "{e}");
        for profile in [Profile::Rdfs, Profile::OwlRl] {
            let r = Reasoner::build_with(&data, profile, DatalogOptions::new()).unwrap();
            match Validator::from_reasoner(&r, &s, UpdatePolicy::Dynamic) {
                Ok(v) => {
                    assert!(given, "{regimes}");
                    let missing = (ex("ann"), "MinCountConstraintComponent".into(), None);
                    assert_eq!(summary(&v), [missing]);
                }
                Err(Error::InvalidArgument(e)) => {
                    assert!(!given && e.contains("sh:entailment"), "{regimes}: {e}");
                }
                Err(e) => panic!("{regimes}: {e}"),
            }
        }
    }
    // Shapes that require nothing read what they are given.
    assert!(Validator::build(&data, &shapes(shape)).unwrap().conforms());
}

#[test]
fn target_membership_follows_types_subjects_and_objects() {
    let s = shapes(
        "ex:ByClass a sh:NodeShape ; sh:targetClass ex:Person ;
           sh:property [ sh:path ex:name ; sh:minCount 1 ] .
         ex:BySubject a sh:NodeShape ; sh:targetSubjectsOf ex:owns ;
           sh:property [ sh:path ex:name ; sh:minCount 1 ] .
         ex:ByObject a sh:NodeShape ; sh:targetObjectsOf ex:owns ;
           sh:property [ sh:path ex:serial ; sh:minCount 1 ] .",
    );
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:a ex:knows ex:b .");
    let v1 = Validator::build_with(&g.commit("v1"), &s, UpdatePolicy::Dynamic, None).unwrap();
    assert_eq!(v1.focus_node_count(), 0);
    load(
        &mut g,
        "ex:a ex:knows ex:b . ex:a a ex:Person . ex:b ex:owns ex:car .",
    );
    let v2 = v1.at(&g.commit("v2")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    assert_eq!(v2.focus_node_count(), 3);
    assert_eq!(
        summary(&v2),
        vec![
            (ex("a"), "MinCountConstraintComponent".into(), None),
            (ex("b"), "MinCountConstraintComponent".into(), None),
            (ex("car"), "MinCountConstraintComponent".into(), None),
        ]
    );
    check_equal_to_fresh(&v2, "targets");
    load(&mut g, "ex:a ex:knows ex:b .");
    let v3 = v2.at(&g.commit("v3")).unwrap();
    assert_eq!(v3.focus_node_count(), 0);
    assert!(v3.conforms());
    assert_eq!(v3.stats().removed_results, 3);
}

#[test]
fn only_declared_shapes_target_their_instances_as_classes() {
    let constraint = "sh:property [ sh:path ex:name ; sh:minCount 1 ]";
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:x a ex:Person .");
    let data = g.commit("v1");
    let count = |ttl: &str| {
        let v = Validator::build(&data, &shapes(ttl)).unwrap();
        (v.conforms(), v.focus_node_count())
    };
    // Shapes because of their parameter: section 2.1.3.3 of the Recommendation gives them no target.
    for node in ["ex:Person", "[]"] {
        let found = count(&format!("{node} a rdfs:Class ; {constraint} ."));
        assert_eq!(found, (true, 0), "{node}");
    }
    let declared = |node: &str| format!("{node} a rdfs:Class , sh:NodeShape ; {constraint} .");
    assert_eq!(count(&declared("ex:Person")), (false, 1));
    let property = "ex:Person a rdfs:Class , sh:PropertyShape ; sh:path ex:name ; sh:minCount 1 .";
    assert_eq!(count(property), (false, 1));
    let blank = format!("{PREFIXES}{}", declared("[]"));
    let e = Shapes::parse(&blank, Format::Turtle, None).unwrap_err();
    assert!(e.to_string().contains("so it must be an IRI"), "{e}");
}

#[test]
fn class_hierarchy_changes_rebuild_only_when_they_matter() {
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
           sh:property [ sh:path ex:name ; sh:minCount 1 ] .",
    );
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:s a ex:Student . ex:x a ex:Animal .");
    let v1 = Validator::build_with(&g.commit("v1"), &s, UpdatePolicy::Dynamic, None).unwrap();
    assert!(v1.conforms());
    // A subclass of an unrelated class changes nothing the shapes use.
    load(
        &mut g,
        "ex:s a ex:Student . ex:x a ex:Animal . ex:Cat rdfs:subClassOf ex:Animal .",
    );
    let v2 = v1.at(&g.commit("v2")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    // Students become persons: every student is a new focus node.
    load(
        &mut g,
        "ex:s a ex:Student . ex:x a ex:Animal . ex:Cat rdfs:subClassOf ex:Animal .
         ex:Student rdfs:subClassOf ex:Person .",
    );
    let v3 = v2.at(&g.commit("v3")).unwrap();
    assert_eq!(v3.mode(), UpdateMode::Rebuild);
    assert!(
        v3.stats()
            .reason
            .as_deref()
            .unwrap()
            .contains("subclasses of <http://example.org/Person>"),
        "{:?}",
        v3.stats().reason
    );
    assert_eq!(summary(&v3).len(), 1);
    check_equal_to_fresh(&v3, "hierarchy");
}

#[test]
fn the_conservative_policy_rebuilds_after_removals_the_shapes_read() {
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetNode ex:a ;
           sh:property [ sh:path ex:name ; sh:minCount 1 ] .",
    );
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:a ex:name \"A\" ; ex:other 1 .");
    let v1 = Validator::build(&g.commit("v1"), &s).unwrap();
    assert_eq!(v1.policy(), UpdatePolicy::Conservative);
    // Removing a triple of a predicate the shapes never read stays incremental.
    load(&mut g, "ex:a ex:name \"A\" .");
    let v2 = v1.at(&g.commit("v2")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    load(&mut g, "ex:a ex:nick \"A\" .");
    let v3 = v2.at(&g.commit("v3")).unwrap();
    assert_eq!(v3.mode(), UpdateMode::Rebuild);
    let reason = v3.stats().reason.clone().unwrap();
    assert!(
        reason.starts_with(
            "triple <http://example.org/a> <http://example.org/name> \"A\" removed in version "
        ),
        "{reason}"
    );
    assert_eq!(summary(&v3).len(), 1);
    // The dynamic policy maintains the same removal.
    let v3d = v2
        .with_policy(UpdatePolicy::Dynamic)
        .at(v3.snapshot())
        .unwrap();
    assert_eq!(v3d.mode(), UpdateMode::Incremental);
    assert_eq!(v3d.results(), v3.results());
    // A union of graphs loses a triple with the last graph that has it, also if the path of commits
    // moves it before. The smallest triple of the first such commit is the reason.
    let name = |s: &str, graph: &str| format!("<{0}{s}> <{0}name> \"A\" <{0}{graph}> .\n", ex(""));
    let mut g = Graph::new_multi(true);
    let mut step = |quads: String| {
        rdf::load_into(&mut g, &quads, Format::NQuads, &ParseOptions::default()).unwrap();
        g.commit("step")
    };
    let first = step(name("a", "g1") + &name("b", "g1") + &name("c", "g1"));
    let moved = step(name("a", "g2") + &name("b", "g1") + &name("c", "g1"));
    let left = step(name("a", "g2"));
    let empty = step(String::new());
    let graphs = Graphs::union([Some(&*ex("g1")), Some(&*ex("g2"))]).unwrap();
    let v = Validator::build_on(&first, &graphs, &s, UpdatePolicy::Conservative).unwrap();
    assert_eq!(v.at(&moved).unwrap().mode(), UpdateMode::Incremental);
    for (to, node) in [(&left, "b"), (&empty, "b")] {
        let reason = v.at(to).unwrap().stats().reason.clone().unwrap();
        let expected = format!(
            "triple <{0}{node}> <{0}name> \"A\" removed in version {1} (",
            ex(""),
            left.version_id()
        );
        assert!(reason.starts_with(&expected), "{reason}");
    }
}

#[test]
fn the_path_of_a_deactivated_property_shape_is_not_read() {
    let s = shapes(
        "ex:S sh:targetNode ex:a ;
           sh:property [ sh:path ex:p ; sh:maxCount 1 ; sh:deactivated true ] .",
    );
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:a ex:p ex:b , ex:c .");
    let before = g.commit("before");
    load(&mut g, "ex:a ex:p ex:b .");
    let after = g.commit("after");
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        let v = Validator::build_with(&before, &s, policy, None).unwrap();
        assert!(v.conforms());
        let moved = v.at(&after).unwrap();
        let st = moved.stats();
        assert_eq!(
            (st.mode, st.affected_focus_nodes, st.work),
            (UpdateMode::Incremental, 0, 0),
            "{st:?}"
        );
        check_equal_to_fresh(&moved, "a deactivated shape");
    }
}

#[test]
fn updates_validate_as_many_focus_nodes_as_a_change_reaches() {
    // Every member reaches every other member through the club: one new member affects all.
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetSubjectsOf ex:memberOf ;
           sh:property [ sh:path ( ex:memberOf [ sh:inversePath ex:memberOf ] ) ;
                         sh:maxCount 300 ] .",
    );
    let mut g = Graph::new_multi(true);
    let members: String = (0..300)
        .map(|i| format!("ex:m{i} ex:memberOf ex:club ; ex:name \"{i}\" .\n"))
        .collect();
    load(&mut g, &members);
    let v1 = Validator::build_with(&g.commit("v1"), &s, UpdatePolicy::Dynamic, None).unwrap();
    assert!(v1.conforms());
    load(&mut g, &format!("{members} ex:new ex:memberOf ex:club ."));
    let v2 = v1.at(&g.commit("v2")).unwrap();
    assert_eq!(v2.results().len(), 301);
    check_equal_to_fresh(&v2, "every focus node");
    // A full validation does the same, so all that the update costs on top is the search.
    let fresh = Validator::build(v2.snapshot(), &s).unwrap();
    let (st, fresh) = (v2.stats(), fresh.stats());
    assert_eq!(
        (st.mode, st.validated_focus_nodes),
        (UpdateMode::Incremental, 301)
    );
    assert!(st.work < fresh.work + fresh.work / 50, "{st:?} {fresh:?}");
    // A change no focus node reads is cheap.
    load(
        &mut g,
        &format!("{members} ex:new ex:memberOf ex:club . ex:m1 ex:name \"x\" ."),
    );
    let v3 = v2.at(&g.commit("v3")).unwrap();
    assert_eq!(v3.mode(), UpdateMode::Incremental);
    assert_eq!(v3.stats().affected_focus_nodes, 0);
}

#[test]
fn the_budget_of_a_search_grows_with_the_data() {
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetClass ex:P ;
           sh:property [ sh:path ex:name ; sh:minLength 2 ] ;
           sh:property [ sh:path ex:knows ; sh:class ex:P ] .",
    );
    let people = |n: usize, name: &str| -> String {
        let line =
            |i| format!("ex:p{i} a ex:P ; ex:name \"{name}\" ; ex:knows ex:p0, ex:p1, ex:p2 .\n");
        (0..n).map(line).collect()
    };
    // The last full validation is one of a few people, or of none, as at the start of a stream.
    for first in [3, 0] {
        let mut g = Graph::new_multi(true);
        load(&mut g, &people(first, "old"));
        let small = g.commit("the first people");
        let mut v = Validator::build_with(&small, &s, UpdatePolicy::Dynamic, None).unwrap();
        for n in 1..=12 {
            load(&mut g, &people(200 * n, "old"));
            v = v.at(&g.commit("more people")).unwrap();
            assert_eq!(v.mode(), UpdateMode::Incremental, "{:?}", v.stats());
        }
        load(&mut g, &people(2_400, "x"));
        v = v.at(&g.commit("other names")).unwrap();
        let st = v.stats();
        assert_eq!(
            (st.mode, st.validated_focus_nodes),
            (UpdateMode::Incremental, 2_400),
            "{first} people at first: {st:?}"
        );
        assert!(st.search_steps > 4096, "{st:?}");
        check_equal_to_fresh(&v, "other names");
    }
}

#[test]
fn a_search_that_takes_longer_than_the_validation_rebuilds() {
    // One focus node at the start of a chain, whose end changes.
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetNode ex:n0 ;
           sh:property [ sh:path [ sh:zeroOrMorePath ex:next ] ; sh:maxCount 3000 ] .",
    );
    let chain = |n: usize| -> String {
        let link = |i| format!("ex:n{i} ex:next ex:n{} .\n", i + 1);
        (0..n).map(link).collect()
    };
    let mut g = Graph::new_multi(true);
    load(&mut g, &chain(500));
    let v = Validator::build_with(&g.commit("short"), &s, UpdatePolicy::Dynamic, None).unwrap();
    load(&mut g, &chain(501));
    let v = v.at(&g.commit("a link more")).unwrap();
    assert_eq!(v.mode(), UpdateMode::Incremental);
    load(&mut g, &chain(3_000));
    let v = v.at(&g.commit("long")).unwrap();
    let reason = v.stats().reason.clone().unwrap();
    assert!(
        reason.contains("search for affected focus nodes exceeded its work budget of 4096"),
        "{reason}"
    );
    assert_eq!(v.results().len(), 1);
    check_equal_to_fresh(&v, "long");
}

#[test]
fn a_search_stops_within_the_neighbours_of_a_node() {
    // The change is read at `ex:x`, to which `n` nodes lead over one of two predicates.
    let s = shapes(
        "ex:S sh:targetNode ex:z ; sh:minCount 1 ;
           sh:path ( [ sh:alternativePath ( ex:p ex:r ) ] ex:q ) .",
    );
    let versions = |n: usize| -> [Snapshot; 2] {
        let data: String = (0..n).map(|i| format!("ex:n{i} ex:p ex:x .\n")).collect();
        let mut g = Graph::new_multi(true);
        load(&mut g, &data);
        let before = g.commit("before");
        load(&mut g, &format!("{data} ex:x ex:q ex:y ."));
        [before, g.commit("after")]
    };
    let policy = UpdatePolicy::Dynamic;
    // The search takes one step at `ex:x`, looks at `n` edges for each predicate, and takes a step at
    // each of the `n` nodes. 4096 = 1 + 3 * 1365.
    let [before, after] = versions(1_365);
    let v = Validator::build_with(&before, &s, policy, None).unwrap();
    let st = v.at(&after).unwrap().stats().clone();
    assert_eq!(
        (st.mode, st.search_steps),
        (UpdateMode::Incremental, 1_366),
        "{st:?}"
    );
    // With more the search ends in its steps, in the second scan, or in the first one. (To validate
    // `ex:z`, which is not there, takes no work.)
    for (n, steps) in [(1_366, 1_365), (3_000, 1), (6_000, 1)] {
        let [before, after] = versions(n);
        let v = Validator::build_with(&before, &s, policy, None).unwrap();
        let st = v.at(&after).unwrap().stats().clone();
        assert_eq!(
            (st.mode, st.search_steps, st.work),
            (UpdateMode::Rebuild, steps, 4_097),
            "{n}: {st:?}"
        );
    }
    // The same for what a reasoner entails.
    let [before, after] = versions(6_000);
    let r = Reasoner::build_with(&before, Profile::Rdfs, DatalogOptions::new()).unwrap();
    let v = Validator::from_reasoner(&r, &s, policy).unwrap();
    let st = v.at(&after).unwrap().stats().clone();
    assert_eq!(
        (st.mode, st.search_steps, st.work),
        (UpdateMode::Rebuild, 1, 4_097),
        "{st:?}"
    );
}

#[test]
fn a_focus_node_that_comes_and_goes_does_not_make_validations_dear() {
    // A thousand focus nodes with nothing to read, and a chain, in the middle of which another one
    // comes and goes.
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetClass ex:P ;
           sh:property [ sh:path [ sh:zeroOrMorePath ex:next ] ; sh:maxCount 3000 ] .",
    );
    let mut data: String = (0..1_000).map(|i| format!("ex:p{i} a ex:P .\n")).collect();
    data.extend((0..6_000).map(|i| format!("ex:n{i} ex:next ex:n{} .\n", i + 1)));
    let mut g = Graph::new_multi(true);
    load(&mut g, &data);
    let mut v = Validator::build_with(&g.commit("v"), &s, UpdatePolicy::Dynamic, None).unwrap();
    let no_attributes = || std::iter::empty::<(&str, Value)>();
    let (node, class) = (ex("n3500"), ex("P"));
    for _ in 0..30 {
        g.add_parallel_edge(&node, &class, Some(rdf::RDF_TYPE), 1, no_attributes())
            .unwrap();
        v = v.at(&g.commit("comes")).unwrap();
        assert!(v.stats().work > 2_500, "{:?}", v.stats());
        g.remove_parallel_edge(&node, &class, rdf::RDF_TYPE)
            .unwrap();
        v = v.at(&g.commit("goes")).unwrap();
        assert_eq!(v.mode(), UpdateMode::Incremental, "{:?}", v.stats());
    }
    // To find out that no focus node reaches the end takes longer than to validate all.
    g.remove_parallel_edge(&ex("n5999"), &ex("n6000"), &ex("next"))
        .unwrap();
    v = v.at(&g.commit("a link less")).unwrap();
    assert_eq!(v.mode(), UpdateMode::Rebuild, "{:?}", v.stats());
    check_equal_to_fresh(&v, "a link less");
}

#[test]
fn statistics_count_the_work_of_an_update() {
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetClass ex:P ;
           sh:property [ sh:path ex:age ; sh:maxCount 1 ] .",
    );
    let mut g = Graph::new_multi(true);
    load(
        &mut g,
        "ex:a a ex:P ; ex:age 1 . ex:b a ex:P ; ex:age 2 . ex:c a ex:P .",
    );
    let v1 = Validator::build_with(&g.commit("v1"), &s, UpdatePolicy::Dynamic, None).unwrap();
    let st = v1.stats();
    assert_eq!(
        (
            st.mode,
            st.validated_focus_nodes,
            st.inserted_results,
            st.version_steps
        ),
        (UpdateMode::Build, 3, 0, 0)
    );
    load(
        &mut g,
        "ex:a a ex:P ; ex:age 1 , 3 . ex:b a ex:P ; ex:age 2 . ex:c a ex:P .",
    );
    let mid = g.commit("v2");
    load(
        &mut g,
        "ex:a a ex:P ; ex:age 1 , 3 . ex:b a ex:P ; ex:age 2 , 4 . ex:c a ex:P .",
    );
    let v3 = v1.at(&g.commit("v3")).unwrap();
    let st = v3.stats();
    assert_eq!(st.mode, UpdateMode::Incremental);
    assert_eq!(st.version_steps, 2);
    assert_eq!(st.changed_triples, 2);
    assert_eq!(st.affected_focus_nodes, 2);
    assert_eq!(st.validated_focus_nodes, 2);
    assert_eq!((st.inserted_results, st.removed_results), (2, 0));
    assert!(st.search_steps >= 2 && st.work > 0 && st.copied_blocks > 0);
    assert_eq!(v3.results_for(&ex("a")).len(), 1);
    assert!(v3.results_for(&ex("c")).is_empty());
    // Moving to the same version is a clone; a sibling or an ancestor is refused.
    assert_eq!(v3.at(v3.snapshot()).unwrap().stats(), v3.stats());
    let v2 = v1.at(&mid).unwrap();
    assert!(matches!(v3.at(&mid), Err(Error::NotDescendant { .. })));
    let other = Graph::new_multi(true).commit("other");
    assert!(matches!(v2.at(&other), Err(Error::UnrelatedLineage)));
}

#[test]
fn counters_report_only_the_results_that_changed() {
    let s = shapes(
        "ex:Many sh:targetNode ex:a ; sh:path ex:p ; sh:minCount 3 .
         ex:Before sh:targetNode ex:a ; sh:path ex:start ; sh:lessThan ex:end .
         ex:Typed sh:targetNode ex:a ; sh:class ex:C .
         ex:One sh:targetClass ex:T1 ; sh:property ex:Shared .
         ex:Two sh:targetClass ex:T2 ; sh:property ex:Shared .
         ex:Shared sh:path ex:name ; sh:minCount 1 .",
    );
    // The value 9 of ex:start is not less than two values of ex:end: two equal results.
    let first = "ex:a ex:p 1 , 2 ; ex:start 9 ; ex:end 3 , 4 . ex:x a ex:T1 .";
    let mut g = Graph::new_multi(true);
    load(&mut g, first);
    let v1 = Validator::build(&g.commit("v1"), &s).unwrap();
    assert_eq!(summary(&v1).len(), 5);
    // What changes, the results gained and lost, and which policies rebuild (the conservative one
    // after removals, both when the subclasses of ex:C change).
    let changes = [
        // Too few values before and after.
        ("ex:p 1 , 2", "ex:p 1", (0, 0), [true, false]),
        // No instance of ex:C before and after.
        (
            "ex:x a ex:T1 .",
            "ex:x a ex:T1 . ex:D rdfs:subClassOf ex:C .",
            (0, 0),
            [true, true],
        ),
        // One of the two equal results goes, or both.
        ("ex:end 3 , 4", "ex:end 3 , 10", (0, 1), [true, false]),
        ("ex:end 3 , 4", "ex:end 10 , 11", (0, 2), [true, false]),
        // The result of the shared property shape passes from ex:One to ex:Two.
        ("a ex:T1", "a ex:T2", (0, 0), [true, false]),
        // One result for another one.
        (
            "ex:p 1 , 2",
            "ex:p 1 , 2 , 3 ; a ex:T1",
            (1, 1),
            [false, false],
        ),
    ];
    for (old, new, counters, rebuilds) in changes {
        let mut b = v1.snapshot().branch();
        load(&mut b, &first.replace(old, new));
        let target = b.commit(new);
        for (policy, rebuilds) in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic]
            .into_iter()
            .zip(rebuilds)
        {
            let v2 = v1.with_policy(policy).at(&target).unwrap();
            let st = v2.stats();
            assert_eq!(
                (st.inserted_results, st.removed_results),
                counters,
                "{new}: {st:?}"
            );
            assert_eq!(st.mode == UpdateMode::Rebuild, rebuilds, "{new}: {st:?}");
            check_equal_to_fresh(&v2, new);
            check_counters(&v1, &v2, new);
        }
    }
}

#[test]
fn versions_share_the_results_they_do_not_change() {
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetClass ex:P ;
           sh:property [ sh:path ex:name ; sh:minCount 1 ] .",
    );
    let mut g = Graph::new_multi(true);
    let doc: String = (0..2000).map(|i| format!("ex:n{i} a ex:P .\n")).collect();
    load(&mut g, &doc);
    let v1 = Validator::build_with(&g.commit("v1"), &s, UpdatePolicy::Dynamic, None).unwrap();
    assert_eq!(v1.result_count(), 2000);
    let mut b = v1.snapshot().branch();
    load(&mut b, &format!("{doc} ex:n7 ex:name \"seven\" ."));
    let v2 = v1.at(&b.commit("named")).unwrap();
    assert_eq!(v2.result_count(), 1999);
    assert_eq!(v2.stats().removed_results, 1);
    // One result list removed: a path of the persistent tree is copied, the rest is shared.
    assert!(v2.stats().copied_blocks <= 4, "{:?}", v2.stats());
    // Siblings are independent.
    let mut c = v1.snapshot().branch();
    load(&mut c, &format!("{doc} ex:n8 ex:name \"eight\" ."));
    let v3 = v1.at(&c.commit("sibling")).unwrap();
    assert!(v3.results_for(&ex("n7")).len() == 1 && v3.results_for(&ex("n8")).is_empty());
    assert!(v2.results_for(&ex("n7")).is_empty() && v2.results_for(&ex("n8")).len() == 1);
    assert_eq!(v1.result_count(), 2000);
}

#[test]
fn named_graphs_are_validated_on_their_own() {
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetClass ex:P ;
           sh:property [ sh:path ex:name ; sh:minCount 1 ] .",
    );
    let doc = "<http://example.org/a> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/P> <http://example.org/g> .
               <http://example.org/b> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/P> .
               <http://example.org/b> <http://example.org/name> \"B\" .";
    let mut g = Graph::new_multi(true);
    rdf::load_into(&mut g, doc, Format::NQuads, &ParseOptions::default()).unwrap();
    let v1 = g.commit("v1");
    let default = Validator::build(&v1, &s).unwrap();
    assert!(default.conforms());
    assert_eq!(default.focus_node_count(), 1);
    let named = Validator::build_with(&v1, &s, UpdatePolicy::Dynamic, Some(&ex("g"))).unwrap();
    assert_eq!(named.graphs(), &Graphs::named(&ex("g")).unwrap());
    assert_eq!(
        summary(&named),
        vec![(ex("a"), "MinCountConstraintComponent".into(), None)]
    );
    let more = format!(
        "{doc}\n<http://example.org/a> <http://example.org/name> \"A\" <http://example.org/g> ."
    );
    rdf::load_into(&mut g, &more, Format::NQuads, &ParseOptions::default()).unwrap();
    let v2 = named.at(&g.commit("v2")).unwrap();
    assert!(v2.conforms() && v2.mode() == UpdateMode::Incremental);
    assert_eq!(
        default.at(v2.snapshot()).unwrap().stats().changed_triples,
        0
    );
    // A graph the snapshot does not hold (yet) is empty, and updates follow what it gets.
    for absent in [ex("later"), "_:later".into()] {
        let v = Validator::build_with(&v1, &s, UpdatePolicy::Dynamic, Some(&absent)).unwrap();
        assert_eq!(v.focus_node_count(), 0);
        assert_eq!(v.at(v2.snapshot()).unwrap().focus_node_count(), 0);
    }
    let v = Validator::build_with(&v1, &s, UpdatePolicy::Dynamic, Some(&ex("later"))).unwrap();
    let mut b = v1.branch();
    let first = doc.lines().next().unwrap().replace("/g>", "/later>");
    let more = format!("{doc}\n{first}");
    rdf::load_into(&mut b, &more, Format::NQuads, &ParseOptions::default()).unwrap();
    let v = v.at(&b.commit("later")).unwrap();
    assert_eq!(v.mode(), UpdateMode::Incremental);
    assert_eq!(summary(&v), summary(&named));
    // What cannot name a graph is an error, not an empty graph.
    for wrong in [
        "",
        "g",
        "http://example.org/g ",
        "\"http://example.org/g\"",
        "_:bad?",
        "<<( http://example.org/a http://example.org/p http://example.org/b )>>",
        "<<( <http://example.org/a> <http://example.org/p> <http://example.org/b> )>>",
    ] {
        let e = Validator::build_with(&v1, &s, UpdatePolicy::Dynamic, Some(wrong)).unwrap_err();
        assert!(
            matches!(&e, Error::InvalidArgument(m) if m.contains("a graph name must be")),
            "{wrong}: {e}"
        );
    }
}

#[test]
fn selected_graphs_are_validated_as_one_graph() {
    let shapes = shapes(RICH);
    let pool = pool();
    let names = [None, Some(ex("g1")), Some(ex("g2"))];
    let selections: [&[usize]; 5] = [&[0], &[1], &[1, 0], &[1, 2], &[0, 1, 2]];
    let policies = [UpdatePolicy::Dynamic, UpdatePolicy::Conservative];
    let mut rng = Rng(0x0451_0451_0451_0451);
    let mut modes = [[0; 2]; 2];
    for history in 0..8 {
        let mut tip = Graph::new_multi(true).commit("empty");
        let mut validators = selections.map(|graphs| {
            let graphs = graphs.iter().map(|&i| names[i].as_deref());
            let graphs = Graphs::union(graphs).unwrap();
            policies.map(|p| Validator::build_on(&tip, &graphs, &shapes, p).unwrap())
        });
        // The triples of each graph.
        let mut model: [BTreeSet<Triple>; 3] = Default::default();
        for step in 0..12 {
            for _ in 0..1 + rng.below(if step < 4 { 25 } else { 4 }) {
                let (i, t) = (rng.below(3), &pool[rng.below(pool.len())]);
                if !model[i].remove(t) {
                    model[i].insert(t.clone());
                }
            }
            let quads: String = model
                .iter()
                .zip(&names)
                .map(|(triples, name)| match name {
                    None => ntriples(triples),
                    Some(g) => ntriples(triples).replace(" .\n", &format!(" <{g}> .\n")),
                })
                .collect();
            let mut g = tip.branch();
            rdf::load_into(&mut g, &quads, Format::NQuads, &ParseOptions::default()).unwrap();
            tip = g.commit("step");
            for (graphs, validators) in selections.iter().zip(&mut validators) {
                // The same triples as the default graph of another snapshot.
                let union = graphs.iter().flat_map(|&i| model[i].clone()).collect();
                let one = commit(&Graph::new_multi(true).commit(""), &union, "");
                let one = Validator::build(&one, &shapes).unwrap();
                for (v, modes) in validators.iter_mut().zip(&mut modes) {
                    let what = format!("history {history} step {step} {:?}", v.graphs());
                    let moved = v.at(&tip).unwrap();
                    assert_eq!(moved.results(), one.results(), "{what}");
                    assert_eq!(moved.focus_node_count(), one.focus_node_count(), "{what}");
                    check_equal_to_fresh(&moved, &what);
                    check_counters(v, &moved, &what);
                    modes[usize::from(moved.mode() == UpdateMode::Rebuild)] += 1;
                    *v = moved;
                }
            }
        }
    }
    let [dynamic, conservative] = modes;
    assert!(
        dynamic[0] > 300 && conservative[0] > 300 && conservative[1] > 30,
        "{modes:?}"
    );
}

#[test]
fn shapes_graphs_are_selected_in_datasets_and_snapshots() {
    // The triples of a shapes graph in two named graphs, some of them in both, and another
    // shapes graph in the default graph.
    let all = rdf::parse_dataset(&format!("{PREFIXES}{RICH}"), Format::Turtle, None).unwrap();
    let names = ["urn:s1", "urn:s2"].map(|g| rdf::Term::iri(g).unwrap());
    let split = all.quads().iter().enumerate().flat_map(|(i, q)| {
        let graphs = [&names[..1], &names[1..], &names[..]][i % 3];
        let (s, p, o) = (q.subject(), q.predicate(), q.object());
        let quad = |g: &rdf::Term| Quad::new(s.clone(), p.clone(), o.clone(), Some(g.clone()));
        graphs.iter().map(move |g| quad(g).unwrap())
    });
    let other = format!("{PREFIXES} ex:Other sh:targetNode ex:x ; sh:nodeKind sh:Literal .");
    let other = rdf::parse_dataset(&other, Format::Turtle, None).unwrap();
    let dataset = Dataset::from_quads(split.chain(other.into_quads()));
    let snapshot = rdf::from_dataset(&dataset, None, "").unwrap();
    let both = Graphs::union([Some("urn:s1"), Some("urn:s2")]).unwrap();

    let model: BTreeSet<Triple> = pool().into_iter().step_by(3).collect();
    let data = commit(&Graph::new_multi(true).commit(""), &model, "");
    let whole = Validator::build(&data, &shapes(RICH)).unwrap();
    assert!(whole.result_count() > 20);
    let selected = Shapes::from_dataset_graphs(&dataset, &both).unwrap();
    let v = Validator::build(&data, &selected).unwrap();
    assert_eq!(v.results(), whole.results());
    // A snapshot labels its blank nodes anew, which reorders the results.
    let selected = Shapes::from_snapshot_graphs(&snapshot, &both).unwrap();
    let v = Validator::build(&data, &selected).unwrap();
    let [mut found, mut expected] = [summary(&v), summary(&whole)];
    found.sort();
    expected.sort();
    assert_eq!(found, expected);
    assert_eq!(selected.targeted_shapes().len(), 5);

    let default = [
        Shapes::from_dataset(&dataset),
        Shapes::from_snapshot(&snapshot),
        Shapes::from_dataset_graphs(&dataset, &Graphs::default()),
        Shapes::from_snapshot_graphs(&snapshot, &Graphs::default()),
    ];
    for shapes in default {
        assert_eq!(shapes.unwrap().targeted_shapes(), [ex("Other").into()]);
    }
    // One of the two graphs has half of every shape, and an absent one has none.
    let half = Graphs::named("urn:s1").unwrap();
    assert!(Shapes::from_snapshot_graphs(&snapshot, &half).is_err());
    let absent = Graphs::named("urn:s3").unwrap();
    let none = Shapes::from_snapshot_graphs(&snapshot, &absent).unwrap();
    assert_eq!(none.shape_count(), 0);
}

#[test]
fn results_carry_paths_severities_and_messages() {
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetNode ex:a ; sh:closed true ;
           sh:property [ sh:path [ sh:inversePath ex:p ] ; sh:minCount 1 ; sh:severity sh:Warning ;
                         sh:message \"needs a p\"@en , \"il faut un p\"@fr ] .",
    );
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:a ex:q \"x\" .");
    let v = Validator::build(&g.commit("v1"), &s).unwrap();
    let results = v.results();
    assert_eq!(results.len(), 2);
    let closed: &ValidationResult = results
        .iter()
        .find(|r| r.constraint_component() == sh("ClosedConstraintComponent"))
        .unwrap();
    assert_eq!(closed.path(), Some(&Path::Predicate(ex("q").into())));
    assert_eq!(closed.value(), Some("\"x\""));
    assert_eq!(closed.severity(), sh("Violation"));
    let min = results
        .iter()
        .find(|r| r.constraint_component() == sh("MinCountConstraintComponent"))
        .unwrap();
    assert_eq!(min.path().unwrap().to_string(), "^<http://example.org/p>");
    assert_eq!(min.severity(), sh("Warning"));
    assert_eq!(min.messages().len(), 2);
    assert!(min.source_shape().starts_with("_:"));
    // The report graph round-trips through a snapshot.
    let report = v.report();
    assert!(!report.conforms());
    let graph = report.to_snapshot("report").unwrap();
    let turtle = rdf::serialize(&graph, Format::Turtle, &Default::default()).unwrap();
    assert!(
        turtle.contains("sh:inversePath") || turtle.contains("inversePath"),
        "{turtle}"
    );
    let view = rdf::RdfView::new(&graph).unwrap();
    assert_eq!(view.quads_with_predicate(&sh("result")).len(), 2);
    assert_eq!(view.quads_with_predicate(&sh("resultMessage")).len(), 2);
    assert_eq!(
        view.quads_with_predicate(&sh("conforms"))[0].object(),
        "\"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>"
    );
    // Its blank nodes are none of those in the values, also when a triple term mentions them.
    let report = |label: &str| {
        let value = format!("<<( <{EX}b> <{EX}q> _:{label} )>>");
        let plain = Vec::<(&str, Value)>::new();
        let mut g = Graph::new_multi(true);
        g.add_nodes([ex("a"), value.clone()]).unwrap();
        g.add_parallel_edge(&ex("a"), &value, Some(&ex("q")), 1, plain)
            .unwrap();
        let v = Validator::build(&g.commit(""), &s).unwrap();
        v.report().to_dataset().unwrap()
    };
    assert!(report("other").to_nquads().contains("_:result2 "));
    assert!(
        report("result2")
            .is_isomorphic(&report("other"), &Default::default())
            .unwrap()
    );
}

/// The named graphs of `tests/data/shapes_graphs.trig` by their names (`"ok/..."`, `"ill/..."`
/// or `"beyond/..."`, see the file), each as the default graph of a dataset of its own.
fn syntax_cases() -> Vec<(String, Dataset)> {
    let text = include_str!("data/shapes_graphs.trig");
    let all = rdf::parse_dataset(text, Format::TriG, None).expect("the cases");
    all.graph_names()
        .into_iter()
        .map(|name| {
            let local = name.as_iri().and_then(|i| i.strip_prefix(EX)).unwrap();
            let local = local
                .replace("well-formed/", "ok/")
                .replace("ill-formed/", "ill/");
            let quads = all.quads().iter().filter(|q| q.graph() == Some(name));
            let graph = quads.map(|q| {
                let (s, p, o) = (q.subject(), q.predicate(), q.object());
                Quad::new(s.clone(), p.clone(), o.clone(), None).unwrap()
            });
            (local, Dataset::from_quads(graph))
        })
        .collect()
}

#[test]
fn shapes_graphs_follow_the_syntax_rules_of_the_recommendation() {
    // The W3C's shapes graph for shapes graphs states most of the rules independently.
    let w3c = include_str!("data/shacl/core/complex/shacl-shacl-data-shapes.ttl");
    let w3c = Shapes::parse(w3c, Format::Turtle, None).unwrap();
    let cases = syntax_cases();
    let mut wrong: Vec<String> = Vec::new();
    for (name, case) in &cases {
        let snapshot = rdf::from_dataset(case, None, name).unwrap();
        if Validator::build(&snapshot, &w3c).unwrap().conforms() == name.starts_with("ill/") {
            wrong.push(format!("{name}: the W3C's shapes graph disagrees"));
        }
        // The same shapes as definitions that nothing targets, alone and beside a targeted shape.
        let target = |p: &str| p.strip_prefix(SH).is_some_and(|p| p.starts_with("target"));
        let untargeted: Vec<Quad> = (case.quads().iter())
            .filter(|q| !target(q.predicate().as_str()))
            .cloned()
            .collect();
        let used = "@prefix sh: <http://www.w3.org/ns/shacl#> .
            <urn:used> sh:targetNode <urn:x> ; sh:nodeKind sh:IRI .";
        let used = rdf::parse_dataset(used, Format::Turtle, None).unwrap();
        let elsewhere = Dataset::from_quads(untargeted.iter().chain(used.quads()).cloned());
        let mut compiled = vec![Shapes::from_dataset(case), Shapes::from_snapshot(&snapshot)];
        if !name.contains("/target") {
            compiled.push(Shapes::from_dataset(&Dataset::from_quads(untargeted)));
            compiled.push(Shapes::from_dataset(&elsewhere));
        }
        for (k, compiled) in compiled.into_iter().enumerate() {
            match compiled {
                Ok(shapes) if name.starts_with("ok/") => {
                    let s = Some(ex("S"));
                    let root = [s.clone(), s, None, Some("urn:used".into())][k].clone();
                    let found = shapes.targeted_shapes();
                    if !found.iter().map(|s| s.to_string()).eq(root) {
                        wrong.push(format!("{name} ({k}) has the targets {found:?}"));
                    }
                }
                Ok(_) => wrong.push(format!("{name} ({k}) is accepted")),
                Err(Error::InvalidArgument(why))
                    if !name.starts_with("ok/") && why.contains("not well-formed: ") => {}
                Err(e) => wrong.push(format!("{name} ({k}): {e}")),
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let count = |group: &str| cases.iter().filter(|(n, _)| n.starts_with(group)).count();
    assert_eq!(
        (count("ok/"), count("ill/"), count("beyond/")),
        (15, 93, 75)
    );
}

#[test]
fn a_path_that_grows_without_bound_is_refused() {
    // Every level refers to the next one twice: 30 levels describe a path of 2^30 steps.
    let levels: String = (0..30)
        .map(|i| format!("_:p{i} sh:inversePath ( _:p{0} _:p{0} ) .\n", i + 1))
        .collect();
    let ttl = format!(
        "{PREFIXES}{levels} _:p30 sh:inversePath ex:p .
         ex:S sh:targetNode ex:x ; sh:path _:p0 ; sh:minCount 1 ."
    );
    let e = Shapes::parse(&ttl, Format::Turtle, None).unwrap_err();
    assert!(e.to_string().contains("more than 10000 steps"), "{e}");
}

#[test]
fn unused_definitions_are_checked_but_change_no_validation() {
    let used = "ex:S sh:targetNode ex:a ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .";
    let unused = "ex:Library a sh:NodeShape ; sh:closed true ; sh:class ex:C ; sh:node ex:Part .
         ex:Part sh:property [ sh:path [ sh:inversePath ex:other ] ; sh:maxCount 1 ] .";
    let with = shapes(&format!("{used} {unused}"));
    assert_eq!(with.shape_count(), 2);
    let mut g = Graph::new_multi(true);
    load(
        &mut g,
        "ex:a ex:name \"A\" ; ex:other 1 . ex:D rdfs:subClassOf ex:C .",
    );
    let v1 = Validator::build(&g.commit("v1"), &with).unwrap();
    assert_eq!((v1.focus_node_count(), v1.conforms()), (1, true));
    // Nothing the definitions read decides about an update: neither the removal of a triple nor
    // a change of the class hierarchy.
    load(&mut g, "ex:a ex:name \"A\" . ex:E rdfs:subClassOf ex:C .");
    let v2 = v1.at(&g.commit("v2")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental, "{:?}", v2.stats());
    assert_eq!(v2.stats().affected_focus_nodes, 0);
    // A deactivated shape ends a recursion, because every node conforms to it, but its parameters
    // are checked like any others.
    let ended = shapes(
        "ex:A sh:targetNode ex:x ; sh:node ex:B ; sh:nodeKind sh:Literal .
         ex:B sh:deactivated true ; sh:node ex:A ; sh:not ex:B .",
    );
    load(&mut g, "ex:x ex:p 1 .");
    let v = Validator::build(&g.commit("v3"), &ended).unwrap();
    assert_eq!(
        summary(&v),
        vec![(ex("x"), "NodeKindConstraintComponent".into(), Some(ex("x")))]
    );
    for (ttl, needle) in [
        (
            "ex:A sh:not ex:A .",
            "#not> (http://example.org/A -> http://example.org/A)",
        ),
        (
            "ex:A sh:property [ sh:path ex:p ; sh:or ( ex:B ) ] . ex:B sh:not ex:A .",
            "#not> (http://example.org/B -> http://example.org/A -> _:",
        ),
        (
            "ex:A sh:deactivated true ; sh:minCount 1 .",
            "not well-formed: shape http://example.org/A: only property shapes",
        ),
        (
            "ex:A sh:deactivated true ; sh:node ex:B . ex:B sh:class \"C\" .",
            "not well-formed: shape http://example.org/B: ",
        ),
        (
            "ex:A sh:deactivated true ; sh:or ( \"no shape\" ) .",
            "not well-formed: shape http://example.org/A: \"no shape\"",
        ),
    ] {
        for target in ["", "ex:A sh:targetNode ex:x .", used] {
            let e = Shapes::parse(&format!("{PREFIXES}{target}{ttl}"), Format::Turtle, None);
            let e = e.unwrap_err().to_string();
            assert!(e.contains(needle), "{target} {ttl}: {e}");
        }
    }
}

#[test]
fn shapes_nest_as_deep_as_the_limit_whatever_their_order() {
    // A chain of shapes, each with a target; the names sort with or against the chain.
    let chain = |n: usize, forwards: bool| {
        let name = |i: usize| format!("ex:s{:03}", if forwards { i } else { 999 - i });
        let links: String = (0..n - 1)
            .map(|i| {
                let (s, t) = (name(i), name(i + 1));
                format!("{s} sh:targetNode ex:x ; sh:node {t} .\n")
            })
            .collect();
        let last = name(n - 1);
        let text = format!("{PREFIXES}{links}{last} sh:nodeKind sh:Literal .");
        Shapes::parse(&text, Format::Turtle, None)
    };
    let data = Graph::new_multi(true).commit("empty");
    let nest = || {
        for forwards in [true, false] {
            let deepest = chain(256, forwards).unwrap();
            assert_eq!(deepest.shape_count(), 256);
            let v = Validator::build(&data, &deepest).unwrap();
            assert_eq!(v.result_count(), 255);
            let e = chain(257, forwards).unwrap_err();
            assert!(e.to_string().contains("more than 256 levels"), "{e}");
        }
    };
    // The main thread of a program on Windows has a stack of 1 MiB.
    std::thread::scope(|scope| {
        let nested = small_stack(1).spawn_scoped(scope, nest);
        nested.unwrap().join().unwrap();
    });
}

#[test]
fn the_first_of_several_mistakes_is_reported() {
    // One shape with a mistake in every parameter. Each is corrected when it is reported.
    let mut mistakes = vec![
        (
            "sh:class \"C\"",
            "<http://www.w3.org/ns/shacl#class> is not an IRI",
        ),
        ("sh:datatype \"D\"", "shacl#datatype> is not an IRI"),
        ("sh:nodeKind ex:K", "K is not a node kind"),
        ("sh:minCount \"x\"", "shacl#minCount> is not a non-negative"),
        ("sh:maxCount \"x\"", "shacl#maxCount> is not a non-negative"),
        (
            "sh:minLength \"x\"",
            "shacl#minLength> is not a non-negative",
        ),
        (
            "sh:maxLength \"x\"",
            "shacl#maxLength> is not a non-negative",
        ),
        (
            "sh:minExclusive ex:o",
            "shacl#minExclusive> is not a literal",
        ),
        (
            "sh:minInclusive ex:o",
            "shacl#minInclusive> is not a literal",
        ),
        (
            "sh:maxExclusive ex:o",
            "shacl#maxExclusive> is not a literal",
        ),
        (
            "sh:maxInclusive ex:o",
            "shacl#maxInclusive> is not a literal",
        ),
        ("sh:flags \"g\"", "invalid flag"),
        ("sh:pattern \"(a\"", "invalid regular expression"),
        ("sh:languageIn ( 1 )", "shacl#languageIn> is not a string"),
        (
            "sh:uniqueLang \"yes\"",
            "shacl#uniqueLang> is not a boolean",
        ),
        ("sh:equals \"p\"", "shacl#equals> is not an IRI"),
        ("sh:disjoint \"p\"", "shacl#disjoint> is not an IRI"),
        ("sh:lessThan \"p\"", "shacl#lessThan> is not an IRI"),
        (
            "sh:lessThanOrEquals \"p\"",
            "shacl#lessThanOrEquals> is not an IRI",
        ),
        ("sh:not \"s\"", "shacl#not> is not a shape"),
        ("sh:and ( \"s\" )", "shacl#and> is not a shape"),
        ("sh:or ( \"s\" )", "shacl#or> is not a shape"),
        ("sh:xone ( \"s\" )", "shacl#xone> is not a shape"),
        ("sh:node \"s\"", "shacl#node> is not a shape"),
        ("sh:property \"s\"", "shacl#property> is not a shape"),
        (
            "sh:qualifiedMinCount \"x\"",
            "shacl#qualifiedMinCount> is not a non-negative",
        ),
        (
            "sh:qualifiedMaxCount \"x\"",
            "shacl#qualifiedMaxCount> is not a non-negative",
        ),
        (
            "sh:qualifiedValueShapesDisjoint \"yes\"",
            "ShapesDisjoint> is not a boolean",
        ),
        (
            "sh:qualifiedValueShape \"s\"",
            "shacl#qualifiedValueShape> is not a shape",
        ),
        (
            "sh:ignoredProperties ( \"p\" )",
            "shacl#ignoredProperties> is not an IRI",
        ),
        ("sh:closed \"yes\"", "shacl#closed> is not a boolean"),
        ("sh:in ex:notAList", "well-formed RDF list"),
    ];
    while !mistakes.is_empty() {
        // The order of the document does not matter.
        let all: String = (mistakes.iter().rev())
            .map(|(ttl, _)| format!("ex:A {ttl} .\n"))
            .collect();
        let ttl = format!("{PREFIXES}ex:A sh:targetNode ex:x ; sh:path ex:p .\n{all}");
        let e = Shapes::parse(&ttl, Format::Turtle, None).unwrap_err();
        let (_, expected) = mistakes.remove(0);
        assert!(e.to_string().contains(expected), "{expected}: {e}");
    }
    // A sibling that is no shape is a mistake of the shape that is disjoint with it, also if that one
    // is deactivated.
    for deactivated in ["", "ex:P sh:deactivated true ."] {
        let ttl = format!(
            "{PREFIXES}{deactivated}
             ex:A sh:property ex:P , ex:Q , ex:R .
             ex:P sh:path ex:p ; sh:qualifiedMinCount 1 ; sh:qualifiedValueShape ex:S ;
               sh:qualifiedValueShapesDisjoint true .
             ex:Q sh:path ex:q ; sh:qualifiedMinCount 1 ; sh:qualifiedValueShape \"q\" .
             ex:R sh:path ex:r ; sh:qualifiedMinCount 1 ; sh:qualifiedValueShape \"a\" ."
        );
        let e = Shapes::parse(&ttl, Format::Turtle, None).unwrap_err();
        let expected = "shape http://example.org/P: \"a\" in \
                        <http://www.w3.org/ns/shacl#qualifiedValueShape> is not a shape";
        assert!(e.to_string().contains(expected), "{e}");
    }
}

#[test]
fn ill_formed_shapes_graphs_are_rejected() {
    for (ttl, needle) in [
        (
            "ex:A a sh:NodeShape ; sh:targetNode ex:x ; sh:not ex:A .",
            "recursive through <http://www.w3.org/ns/shacl#not> \
             (http://example.org/A -> http://example.org/A)",
        ),
        (
            "ex:A a sh:NodeShape ; sh:targetNode ex:x ; sh:node ex:B , ex:C . ex:C sh:node ex:B .
             ex:B sh:or ( ex:D ex:C ) . ex:D sh:xone ( ex:E ex:A ) . ex:E sh:class ex:K .",
            "recursive through <http://www.w3.org/ns/shacl#xone> (http://example.org/D -> \
             http://example.org/A -> http://example.org/B -> http://example.org/D)",
        ),
        (
            "ex:A a sh:NodeShape ; sh:property ex:P .
             ex:P sh:path ex:p ; sh:qualifiedMaxCount 1 ; sh:qualifiedValueShape ex:A .",
            "recursive through <http://www.w3.org/ns/shacl#qualifiedMaxCount>",
        ),
        (
            "ex:A a sh:NodeShape ; sh:property ex:P , [ sh:path ex:q ; sh:qualifiedMinCount 1 ;
               sh:qualifiedValueShape ex:A ] .
             ex:P sh:path ex:p ; sh:qualifiedMinCount 1 ; sh:qualifiedValueShapesDisjoint true ;
               sh:qualifiedValueShape [ sh:class ex:C ] .",
            "recursive through <http://www.w3.org/ns/shacl#qualifiedValueShapesDisjoint>",
        ),
        (
            "ex:A sh:targetNode ex:x ; sh:path ex:p ; sh:minCount \"x\" .",
            "not a non-negative integer",
        ),
        (
            "ex:A sh:targetNode ex:x ; sh:minCount 1 .",
            "only property shapes have",
        ),
        (
            "ex:A sh:targetNode ex:x ; sh:pattern \"(a\" .",
            "shape http://example.org/A: invalid regular expression",
        ),
        (
            "ex:A sh:targetNode ex:x ; sh:pattern \"a\" ; sh:flags \"g\" .",
            "invalid flag",
        ),
        (
            "ex:A sh:targetNode ex:x ; sh:property [ sh:minCount 1 ] .",
            "no sh:path",
        ),
        (
            "ex:A sh:targetNode ex:x ; sh:nodeKind ex:Other .",
            "not a node kind",
        ),
        (
            "ex:A sh:targetNode ex:x ; sh:in ex:notAList .",
            "well-formed RDF list",
        ),
        ("ex:A sh:targetClass \"C\" .", "not an IRI"),
        (
            "ex:A sh:targetNode ex:x ; sh:closed \"yes\" .",
            "not a boolean",
        ),
        (
            "ex:A sh:targetNode ex:x ; sh:property [ sh:path [ ex:weird ex:p ] ; sh:minCount 1 ] .",
            "not a SHACL property path",
        ),
    ] {
        let e = Shapes::parse(&format!("{PREFIXES}{ttl}"), Format::Turtle, None).unwrap_err();
        assert!(
            matches!(e, Error::InvalidArgument(_)) && e.to_string().contains(needle),
            "{ttl}: {e}"
        );
    }
    for pattern in [
        format!("{}x{}", "(".repeat(10_000), ")".repeat(10_000)),
        format!("{}[b]{}", "[a-".repeat(20_000), "]".repeat(20_000)),
    ] {
        let ttl = format!("{PREFIXES}ex:A sh:targetNode ex:x ; sh:pattern \"{pattern}\" .");
        let e = Shapes::parse(&ttl, Format::Turtle, None).unwrap_err();
        assert!(e.to_string().contains("nested more than 128 levels deep"));
    }
    // Unused ill-formed paths and deactivated recursion are fine.
    let ok = shapes(
        "ex:A a sh:NodeShape ; sh:targetNode ex:x . _:p sh:alternativePath ( ex:p ) .
         ex:B sh:targetNode ex:x ; sh:deactivated true ; sh:node ex:B .",
    );
    assert_eq!(ok.targeted_shapes(), vec![ex("A").into()]);
    // A simple graph holds no RDF.
    let mut simple = Graph::directed();
    simple.add_node("a").unwrap();
    assert!(matches!(
        Validator::build(&simple.commit(""), &ok),
        Err(Error::RequiresMultigraph)
    ));
}

#[test]
fn shapes_compile_from_snapshots_and_datasets_alike() {
    let ttl = format!("{PREFIXES}{RICH}");
    let from_text = Shapes::parse(&ttl, Format::Turtle, None).unwrap();
    let snapshot = rdf::parse(&ttl, Format::Turtle, &ParseOptions::default(), "shapes").unwrap();
    let from_snapshot = Shapes::from_snapshot(&snapshot).unwrap();
    assert_eq!(from_text.shape_count(), from_snapshot.shape_count());
    assert_eq!(from_text.targeted_shapes(), from_snapshot.targeted_shapes());
    assert_eq!(
        from_text.targeted_shapes(),
        [
            "CompanyShape",
            "EmployeeShape",
            "PersonShape",
            "Student",
            "TagShape"
        ]
        .map(|s| std::sync::Arc::from(ex(s)))
        .to_vec()
    );
}

/// What a validation reads, one shape for each way to read.
const READERS: &str = "
ex:Subjects sh:targetSubjectsOf ex:p ; sh:property [ sh:path ex:q ; sh:maxCount 1 ] .
ex:Path sh:targetNode ex:a ; sh:property [ sh:path ( ex:r [ sh:inversePath ex:s ] ) ; sh:maxCount 1 ] .
ex:Class sh:targetClass ex:T ; sh:nodeKind sh:IRI .
ex:Closed sh:targetNode ex:c ; sh:closed true ; sh:ignoredProperties ( ex:p ex:q ex:r ex:s rdf:type ) .
";

/// Makes the parallel edge if it is not there, or removes it.
fn toggle(g: &mut Graph, [s, o, key]: [&str; 3]) {
    if g.remove_parallel_edge(s, o, key).is_ok() {
        return;
    }
    for id in [s, o] {
        if !g.has_node(id) {
            g.add_node(id).unwrap();
        }
    }
    let none = Vec::<(&str, Value)>::new();
    g.add_parallel_edge(s, o, Some(key), 1, none).unwrap();
}

#[test]
fn a_validation_fails_where_it_reads_an_edge_that_is_no_triple() {
    let shapes = shapes(READERS);
    let [a, b, c, class] = ["a", "b", "c", "T"].map(ex);
    let [p, q, r, s] = ["p", "q", "r", "s"].map(ex);
    let kind = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    let under = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
    let (bad, one) = ("bad id", "\"1\"");
    let other_graph = format!("{p} {EX}g");
    // An edge that is no triple, and whether the validation of the default graph reads it.
    let cases: [([&str; 3], bool); 18] = [
        ([bad, &b, &p], true),
        ([one, &b, &p], true),
        ([&b, bad, &p], true),
        ([bad, &b, &other_graph], false),
        ([bad, &class, kind], true),
        ([one, &class, kind], true),
        ([bad, &class, under], true),
        ([&b, bad, kind], false),
        // Of the node `ex:a`, and of no other one.
        ([&a, bad, &r], true),
        ([&b, bad, &r], false),
        ([bad, &a, &r], false),
        ([&a, bad, &q], false),
        // Of `ex:b`, to which `ex:a ex:r ex:b` leads, backwards.
        ([bad, &b, &s], true),
        ([&b, bad, &s], false),
        // Every edge from `ex:c`.
        ([&c, &b, "knows"], true),
        ([&c, bad, &s], true),
        ([&b, &c, "knows"], false),
        ([&a, &b, "knows"], false),
    ];
    let mut g = Graph::new_multi(true);
    toggle(&mut g, [&a, &b, &r]);
    let start = g.commit("triples");
    let build = |s: &Snapshot| Validator::build_with(s, &shapes, UpdatePolicy::Dynamic, None);
    let v = build(&start).unwrap();
    for (edge, read) in cases {
        let mut g = start.branch();
        toggle(&mut g, edge);
        let with = g.commit("no triple");
        assert_eq!(build(&with).is_err(), read, "{edge:?}");
        assert_eq!(v.at(&with).is_err(), read, "{edge:?}");
    }
    // A path is followed back from a change to its focus nodes, and nobody asks whose edges it meets.
    let mut g = start.branch();
    toggle(&mut g, [bad, &b, &r]);
    let unread = build(&g.commit("no focus node")).unwrap();
    toggle(&mut g, [&c, &b, &s]);
    let next = unread.at(&g.commit("a change after it")).unwrap();
    assert_eq!(next.stats().mode, UpdateMode::Incremental);
    check_equal_to_fresh(&next, "after an edge that nobody reads");
}

/// The subject, the object and the key of an edge.
type Edge<'a> = [&'a str; 3];

#[test]
fn a_class_check_fails_where_it_walks_up_to_an_edge_that_is_no_triple() {
    let shapes = shapes("ex:S sh:targetNode ex:x ; sh:not [ sh:class ex:B ] .");
    let kind = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    let under = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
    let [x, a, c, other] = ["x", "A", "C", "Other"].map(ex);
    let build = |s: &Snapshot, policy| Validator::build_with(s, &shapes, policy, None);
    // The wrong edges that are there before, the change, and whether a validation reads a wrong edge.
    let cases: [(&[Edge], Edge, bool); 4] = [
        (&[], [&a, "bad", under], true),
        (&[[&c, "bad", under]], [&a, &c, under], true),
        (&[], [&other, "bad", under], false),
        (&[[&c, "bad", under]], [&other, &c, under], false),
    ];
    for policy in [UpdatePolicy::Dynamic, UpdatePolicy::Conservative] {
        for (wrong, change, read) in cases {
            let mut g = Graph::new_multi(true);
            toggle(&mut g, [&x, &a, kind]);
            wrong.iter().for_each(|edge| toggle(&mut g, *edge));
            let v = build(&g.commit("before"), policy).unwrap();
            toggle(&mut g, change);
            let after = g.commit("after");
            match (v.at(&after), build(&after, policy)) {
                (Ok(moved), Ok(_)) => {
                    assert!(!read, "{change:?}");
                    check_equal_to_fresh(&moved, "a wrong edge that nothing reads");
                    // It stays there, and costs later updates nothing.
                    toggle(&mut g, [&x, &c, &ex("p")]);
                    let next = moved.at(&g.commit("later")).unwrap();
                    assert_eq!(next.mode(), UpdateMode::Incremental, "{:?}", next.stats());
                }
                (Err(moved), Err(new)) => {
                    assert!(read, "{change:?}: {new}");
                    assert_eq!(moved, new);
                }
                (moved, new) => panic!("{policy:?} {change:?}: {moved:?}, but a new one: {new:?}"),
            }
        }
    }
}

/// Follows versions with random edges, some of them no triples, with a validator and a reasoner. Counts
/// the versions on which each of them succeeds and fails.
fn follow_versions(mut seed: u64, steps: usize) -> [[usize; 2]; 2] {
    let shapes = shapes(READERS);
    let mut below = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % n
    };
    let nodes = ["a", "b", "c", "T"].map(ex);
    let predicates = [
        ex("p"),
        ex("q"),
        ex("r"),
        ex("s"),
        "http://www.w3.org/1999/02/22-rdf-syntax-ns#type".into(),
        "http://www.w3.org/2000/01/rdf-schema#subClassOf".into(),
    ];
    let mut g = Graph::new_multi(true);
    let start = g.commit("empty");
    let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
    let (mut v, mut r) = (
        Validator::build_with(&start, &shapes, UpdatePolicy::Dynamic, None).unwrap(),
        Reasoner::build_with(&start, Profile::Rdfs, options).unwrap(),
    );
    let mut no_triples: Vec<[String; 3]> = Vec::new();
    let mut counts = [[0; 2]; 2];
    for step in 0..steps {
        let mut edge = [
            nodes[below(4)].clone(),
            nodes[below(4)].clone(),
            predicates[below(6)].clone(),
        ];
        if below(12) == 0 {
            let i = below(3);
            edge[i] = ["bad id", "\"1", "knows"][i].into();
            if below(3) == 0 {
                edge[0] = "\"1\"".into();
            }
            no_triples.push(edge.clone());
        }
        toggle(&mut g, edge.each_ref().map(|s| &**s));
        if below(6) == 0 {
            // They go again.
            for edge in no_triples.drain(..) {
                // (One that was drawn twice is gone already.)
                let _ = g.remove_parallel_edge(&edge[0], &edge[1], &edge[2]);
            }
        }
        let now = g.commit("step");
        let fresh = Validator::build_with(&now, &shapes, UpdatePolicy::Dynamic, None);
        match (v.at(&now), fresh) {
            (Ok(next), Ok(_)) => {
                check_equal_to_fresh(&next, &format!("step {step}"));
                next.report().to_dataset().unwrap();
                v = next;
                counts[0][0] += 1;
            }
            (Err(a), Err(b)) => {
                assert_eq!(a, b, "step {step}");
                counts[0][1] += 1;
            }
            (a, b) => panic!("step {step}: {a:?}, but a new one: {b:?}"),
        }
        let fresh = Reasoner::build_with(&now, Profile::Rdfs, options);
        // It reads every edge of its graph.
        let quads = RdfView::new(&now).unwrap().quads();
        assert_eq!(
            fresh.is_ok(),
            quads.iter().all(|q| q.check().is_ok()),
            "step {step}"
        );
        match (r.at(&now), fresh) {
            (Ok(next), Ok(fresh)) => {
                assert_eq!(next.triples(), fresh.triples(), "step {step}");
                r = next;
                counts[1][0] += 1;
            }
            (Err(a), Err(b)) => {
                assert_eq!(a, b, "step {step}");
                counts[1][1] += 1;
            }
            (a, b) => panic!("step {step}: {a:?}, but a new one: {b:?}"),
        }
    }
    counts
}

#[test]
fn validations_and_reasoners_fail_on_the_versions_on_which_new_ones_fail() {
    let mut sum = [0; 4];
    for seed in 0..4 {
        let counts = follow_versions(seed, 150);
        let all = counts.iter().flatten();
        sum.iter_mut().zip(all).for_each(|(sum, n)| *sum += n);
    }
    assert!(sum.iter().all(|&n| n > 30), "{sum:?}");
}

// ---------------------------------------------------------------------------------------------
// SHACL-SPARQL.

/// Declares the prefix `ex:` for the queries of `ex:voc`.
const VOC: &str = "ex:voc <http://www.w3.org/ns/shacl#declare> [ sh:prefix \"ex\" ;
    sh:namespace \"http://example.org/\"^^<http://www.w3.org/2001/XMLSchema#anyURI> ] . ";

fn snapshot(ttl: &str) -> Snapshot {
    let mut g = Graph::new_multi(true);
    load(&mut g, ttl);
    g.commit("data")
}

/// The results as focus node, path, value, component, source constraint and messages, shortened.
fn rows(results: &[ValidationResult]) -> Vec<String> {
    let short = |s: &str| {
        s.replace(EX, "")
            .replace(SH, "")
            .replace("ConstraintComponent", "")
    };
    let row = |r: &ValidationResult| {
        let path = r.path().map(|p| p.to_string());
        let parts = [
            Some(r.focus_node().to_string()),
            path,
            r.value().map(String::from),
            Some(r.constraint_component().to_string()),
            r.source_constraint().map(String::from),
            Some(r.messages().join(", ")).filter(|m| !m.is_empty()),
        ];
        let parts = parts.into_iter().map(|p| short(&p.unwrap_or("-".into())));
        parts.collect::<Vec<_>>().join(" ")
    };
    results.iter().map(row).collect()
}

#[test]
fn sparql_solution_limit_is_per_query_and_follows_the_validator() {
    let shapes = shapes(&format!(
        "{VOC}ex:S sh:targetSubjectsOf ex:p ; sh:sparql [ sh:prefixes ex:voc ;
            sh:select \"SELECT DISTINCT $this WHERE {{ $this ex:p ?value }}\" ] ."
    ));
    let mut g = Graph::new_multi(true);
    let empty = g.commit("empty");
    load(&mut g, "ex:a ex:p ex:x . ex:b ex:p ex:y .");
    let two = g.commit("one solution per target");
    load(&mut g, "ex:a ex:p ex:x . ex:b ex:p ex:y , ex:z .");
    let over = g.commit("two solutions before DISTINCT");
    g.remove_parallel_edge(&ex("a"), &ex("x"), &ex("p"))
        .unwrap();
    let removed = g.commit("still two solutions after a removal");
    g.remove_parallel_edge(&ex("b"), &ex("y"), &ex("p"))
        .unwrap();
    let back = g.commit("one solution again");
    let graphs = Graphs::default();
    let policy = UpdatePolicy::Conservative;
    let check = |result: Result<Validator, Error>| {
        let Error::LimitExceeded(message) = result.unwrap_err() else {
            panic!("expected a solution limit error");
        };
        assert!(
            message.contains(&ex("S")) && message.contains("max_solutions"),
            "{message}"
        );
    };
    let limited = |s| Validator::build_on_with_limit(s, &graphs, &shapes, policy, Some(1));
    let reasoner =
        |s| Reasoner::build_on(s, &graphs, Profile::Rdfs, DatalogOptions::new()).unwrap();
    check(limited(&over));
    assert_eq!(Validator::build(&over, &shapes).unwrap().result_count(), 2);
    let base = limited(&empty).unwrap();
    let entailed =
        Validator::from_reasoner_with_limit(&reasoner(&empty), &shapes, policy, Some(1)).unwrap();
    for policy in [policy, UpdatePolicy::Dynamic] {
        let v = base.with_policy(policy).at(&two).unwrap();
        assert_eq!(v.result_count(), 2);
        check(v.clone().at(&over));
        check(v.at(&removed));
        check_equal_to_fresh(&v, "after a failed update");
        check_equal_to_fresh(&v.at(&back).unwrap(), "reuse after a failed update");
        let v = entailed.with_policy(policy).at(&two).unwrap();
        check(v.at_reasoner(&reasoner(&over)));
        assert_eq!(v.result_count(), 2);
    }
}

#[test]
fn sparql_solution_limit_also_checks_unjoined_intermediate_rows_on_update() {
    let shapes = shapes(&format!(
        "{VOC}ex:S sh:targetNode ex:a ; sh:sparql [ sh:prefixes ex:voc ;
            sh:select \"SELECT $this WHERE {{ {{ ?x ex:p ?y }} UNION {{ ?x ex:q ?y }} $this ex:link ?x }}\" ] ."
    ));
    let mut g = Graph::new_multi(true);
    let start = g.commit("empty");
    load(&mut g, "ex:b ex:p 1 , 2 , 3 .");
    let end = g.commit("no link from the focus node");
    let build = |s| {
        Validator::build_on_with_limit(
            s,
            &Graphs::default(),
            &shapes,
            UpdatePolicy::Dynamic,
            Some(2),
        )
    };
    assert!(Validator::build(&end, &shapes).unwrap().conforms());
    assert!(matches!(build(&end), Err(Error::LimitExceeded(_))));
    assert!(matches!(
        build(&start).unwrap().at(&end),
        Err(Error::LimitExceeded(_))
    ));
}

#[test]
fn sparql_constraints_report_what_their_queries_return() {
    let data = snapshot(
        "ex:a ex:label \"Spanien\"@de , \"Spain\"@en ; ex:next ex:b .
         ex:b ex:label \"x\" ; ex:next ex:c . ex:c ex:next ex:d .",
    );
    let check = |ttl: &str, expected: &[&str]| {
        let shapes = shapes(&format!("{VOC}{ttl}"));
        let v = Validator::build(&data, &shapes).unwrap();
        assert_eq!(rows(&v.results()), expected, "{ttl}");
        v
    };
    // A node shape: ?value and an IRI as ?path are those of the result.
    let v = check(
        "ex:S sh:targetSubjectsOf ex:label ; sh:severity sh:Warning ; sh:sparql ex:German .
         ex:German sh:prefixes ex:voc ; sh:message \"{?value} of {$this} is not {?none}\"@en ;
           sh:select \"\"\"SELECT $this (ex:label AS ?path) ?value ?none WHERE {
             $this ex:label ?value . FILTER(!langMatches(lang(?value), 'de')) }\"\"\" .",
        &[
            "a <label> \"Spain\"@en SPARQL German \"Spain of a is not {?none}\"@en",
            "b <label> \"x\" SPARQL German \"x of b is not {?none}\"@en",
        ],
    );
    assert_eq!(v.results()[0].severity(), sh("Warning"));
    let report = rdf::serialize(
        &v.report().to_snapshot("").unwrap(),
        Format::NQuads,
        &Default::default(),
    );
    let source = format!("<{SH}sourceConstraint> <{EX}German>");
    assert_eq!(report.unwrap().matches(&source).count(), 2);
    // Without a ?value the value node of a node shape is the focus node; a ?path that is no IRI does
    // not count.
    check(
        "ex:S sh:targetNode ex:a ; sh:message \"shape\" ; sh:sparql ex:Q . ex:Q sh:prefixes ex:voc ;
           sh:select \"SELECT $this ('p' AS ?path) { FILTER EXISTS { $this ex:next ?x } }\" .",
        &["a - a SPARQL Q \"shape\""],
    );
    // One result for each solution, with the path of the property shape. ?message goes first.
    check(
        "ex:S sh:targetNode ex:a ; sh:path ( ex:next ex:next ) ; sh:message \"shape\" ;
           sh:sparql ex:Q , ex:R .
         ex:Q sh:prefixes ex:voc ; sh:message \"of {$this}\" ;
           sh:select \"SELECT $this { { $this $PATH ?x } UNION { $this $PATH ?x } }\" .
         ex:R sh:prefixes ex:voc ; sh:message \"constraint\" ;
           sh:select \"\"\"SELECT $this ?value (CONCAT('{?value} at ', STR($this)) AS ?message)
                      (ex:next AS ?path) { $this $PATH ?value }\"\"\" .",
        &[
            "a <next> c SPARQL R \"c at a\"",
            "a <next>/<next> - SPARQL Q \"of a\"",
            "a <next>/<next> - SPARQL Q \"of a\"",
        ],
    );
    // A shape conforms if its queries find nothing, also inside others.
    check(
        "ex:S sh:targetSubjectsOf ex:next ; sh:not ex:Leaf ; sh:property [ sh:path ex:next ; sh:node ex:Leaf ] .
         ex:Leaf sh:sparql [ sh:prefixes ex:voc ; sh:select \"SELECT $this { $this ex:next ?x }\" ] .",
        &["a <next> b Node - -", "b <next> c Node - -"],
    );
}

#[test]
fn constraint_components_check_their_parameters() {
    let data = snapshot("ex:a ex:size 1 , 5 , 9 ; ex:p ex:b . ex:b ex:size 7 .");
    let components = format!(
        "{VOC}
         ex:Range a sh:ConstraintComponent ; sh:message \"component {{$min}}\" ;
           sh:parameter [ sh:path ex:min ] , [ sh:path ex:max ; sh:optional true ] ;
           sh:validator [ a sh:SPARQLAskValidator ; sh:ask \"\"\"ASK {{
             FILTER($value >= $min && (!bound($max) || $value <= $max)) }}\"\"\" ] .
         ex:Has a sh:ConstraintComponent ; sh:message \"component\" ; sh:parameter [ sh:path ex:has ] ;
           sh:nodeValidator [ a sh:SPARQLSelectValidator ; sh:message \"{{?this}} has no {{$has}}\" ;
             sh:prefixes ex:voc ; sh:select \"SELECT $this {{ FILTER NOT EXISTS {{ $this ?p $has }} }}\" ] ;
           sh:propertyValidator [ a sh:SPARQLSelectValidator ;
             sh:select \"SELECT $this ?value {{ $this $PATH ?value FILTER(?value = $has) }}\" ] .
         ex:Other a sh:ConstraintComponent ; sh:parameter [ sh:path ex:other ] ;
           sh:nodeValidator [ a sh:SPARQLSelectValidator ; sh:select \"SELECT $this {{}}\" ] .
         sh:MinCountConstraintComponent a sh:ConstraintComponent ; sh:parameter [ sh:path sh:minCount ] ;
           sh:validator [ a sh:SPARQLAskValidator ; sh:ask \"ASK {{ FILTER(false) }}\" ] . "
    );
    let check = |ttl: &str, expected: &[&str]| {
        let v = Validator::build(&data, &shapes(&format!("{components}{ttl}"))).unwrap();
        assert_eq!(rows(&v.results()), expected, "{ttl}");
    };
    // ASK tells for each value node whether it conforms; an optional parameter may be missing.
    check(
        "ex:S sh:targetNode ex:a ; sh:path ex:size ; sh:message \"shape\" ; ex:min 2 ; ex:max 8 .
         ex:T sh:targetNode 3 , 1 ; ex:min 2 . ex:U sh:targetNode ex:a ; ex:max 0 .",
        &[
            "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer> - \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> Range - \"component 2\"",
            "a <size> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> Range - \"component 2\"",
            "a <size> \"9\"^^<http://www.w3.org/2001/XMLSchema#integer> Range - \"component 2\"",
        ],
    );
    // SELECT has a validator for each kind of shape, and a constraint for each value.
    check(
        "ex:S sh:targetNode ex:a ; ex:has ex:b , ex:c , 5 .
         ex:T sh:targetNode ex:a ; sh:path ex:size ; ex:has 5 , 6 .",
        &[
            "a - a Has - \"a has no c\"",
            "a <size> \"5\"^^<http://www.w3.org/2001/XMLSchema#integer> Has - \"component\"",
        ],
    );
    // No validator for property shapes: the constraint is ignored. The components of SHACL Core are
    // built in.
    check(
        "ex:S sh:targetNode ex:a ; sh:path ex:size ; ex:other 1 ; sh:minCount 3 .
         ex:T sh:targetNode ex:a ; ex:other 1 .",
        &["a - a Other - -"],
    );
}

#[test]
fn a_failure_of_a_query_is_an_error_and_not_a_result() {
    let shapes = shapes(&format!(
        "{VOC} ex:S sh:targetSubjectsOf ex:p ; sh:sparql ex:Q . ex:Q sh:prefixes ex:voc ;
           sh:select \"SELECT $this ?value (?value = ex:bad AS ?failure) {{ $this ex:p ?value }}\" ."
    ));
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:a ex:p 1 .");
    let v = Validator::build_with(&g.commit(""), &shapes, UpdatePolicy::Dynamic, None).unwrap();
    assert_eq!(v.result_count(), 1);
    load(&mut g, "ex:a ex:p 1 . ex:b ex:p ex:bad .");
    let bad = g.commit("");
    for failed in [v.at(&bad), Validator::build(&bad, &shapes)] {
        let e = failed.unwrap_err();
        let why = "the validation failed: for the focus node http://example.org/b a solution";
        assert!(
            matches!(&e, Error::InvalidArgument(m) if m.contains(why)),
            "{e}"
        );
    }
    // The validator is what it was, and goes on where the data are right again.
    load(&mut g, "ex:a ex:p 1 . ex:b ex:p ex:good .");
    let good = v.at(&g.commit("")).unwrap();
    assert_eq!(
        (good.mode(), good.result_count()),
        (UpdateMode::Incremental, 2)
    );
}

#[test]
fn updates_validate_what_a_query_connects_to_a_change() {
    let mut g = Graph::new_multi(true);
    let people: String = (0..40)
        .map(|i| {
            format!(
                "ex:n{i} a ex:Person ; ex:boss ex:n{} ; ex:mail \"{i}\" . ",
                i / 2
            )
        })
        .collect();
    load(&mut g, &people);
    let first = g.commit("first");
    load(&mut g, &format!("{people} ex:n7 ex:mail \"30\" ."));
    let mail = g.commit("a mail address of two people");
    load(
        &mut g,
        &format!("{people} ex:n7 ex:mail \"30\" . ex:limit ex:max 3 ."),
    );
    let limit = g.commit("a limit");
    let shape = |query: &str| {
        shapes(&format!(
            "{VOC} ex:S sh:targetClass ex:Person ; sh:sparql [ sh:prefixes ex:voc ; sh:select \"{query}\" ] ."
        ))
    };
    let follow = |query: &str, expected: [(u64, usize); 2]| {
        let mut v =
            Validator::build_with(&first, &shape(query), UpdatePolicy::Dynamic, None).unwrap();
        for (next, (validated, results)) in [&mail, &limit].into_iter().zip(expected) {
            v = v.at(next).unwrap();
            assert_eq!(v.mode(), UpdateMode::Incremental, "{query}");
            let found = (v.stats().validated_focus_nodes, v.result_count());
            assert_eq!(found, (validated, results), "{query}");
            check_equal_to_fresh(&v, query);
        }
    };
    // Those who have the address, by the pattern that shares it.
    follow(
        "SELECT $this ?value { $this ex:mail ?value . ?other ex:mail ?value FILTER(?other != $this) }",
        [(2, 2), (0, 2)],
    );
    // Everyone below n7, along the path: 14, 15, 28 to 31.
    follow(
        "SELECT $this ?value { $this ex:boss+ ?b . ?b ex:mail ?value FILTER(?b != $this && ?value = '30') }",
        [(6, 6), (0, 6)],
    );
    // Aggregates of a group are followed like the pattern.
    follow(
        "SELECT $this (COUNT(?m) AS ?value) { $this ex:mail ?m } GROUP BY $this HAVING(COUNT(?m) > 1)",
        [(1, 1), (0, 1)],
    );
    // ?l has no connection to $this, so a change of the limit concerns everyone. A path that may be
    // empty needs to know that a node is in the graph, which any triple of it can tell.
    follow(
        "SELECT $this { ex:limit ex:max ?l . $this ex:boss* ?b } GROUP BY $this ?l HAVING(COUNT(?b) > ?l)",
        [(1, 0), (40, 36)],
    );
    // The conservative policy rebuilds after a removal of something that a query reads.
    let v = Validator::build(
        &limit,
        &shape("SELECT $this { $this ex:boss/ex:mail '30' }"),
    )
    .unwrap();
    load(&mut g, &people);
    let back = v.at(&g.commit("without both")).unwrap();
    assert_eq!(back.mode(), UpdateMode::Rebuild);
    assert!(
        back.stats().reason.as_ref().unwrap().contains("mail"),
        "{:?}",
        back.stats()
    );
}

/// Where a triple without a path from the focus node matters all the same: `ex:a` is the only focus
/// node, and the second triples are added to the first.
#[test]
fn updates_find_the_dependencies_that_do_not_follow_a_path() {
    let one = "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>";
    let two = "\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>";
    // The same time for ORDER BY, but two terms.
    let day = "\"2026-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime>";
    let stamp = "\"2026-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTimeStamp>";
    let [day_term, stamp_term] =
        [day, stamp].map(|t| format!("<<( ex:s ex:t <<( ex:s ex:t {t} )>> )>>"));
    let in_ids = |t: &str| t.replace("ex:s", "<ex:s>").replace("ex:t", "<ex:t>");
    let [day_id, stamp_id] = [&day_term, &stamp_term].map(|t| in_ids(t));
    let days = format!(
        "ex:a ex:p ex:u , ex:v . ex:u ex:q {stamp} . ex:v ex:q {day} . ex:fixed ex:r {day} , {stamp} ."
    );
    let day_terms = days.replace(day, &day_term).replace(stamp, &stamp_term);
    let unrelated = "ex:a ex:unrelated ex:z .";
    for (query, data, added, before, after) in [
        // A path of length zero leads from a node of the graph to itself. ex:a becomes one.
        (
            "SELECT $this { $this ex:p* ?x }",
            "ex:b ex:p ex:c .",
            "ex:a ex:other 1 .",
            vec![],
            vec!["ex:a"],
        ),
        (
            "SELECT $this { ?x (ex:p|ex:q)? $this }",
            "ex:b ex:p ex:c .",
            "ex:c ex:r ex:a .",
            vec![],
            vec!["ex:a"],
        ),
        // The steps of a sequence meet in variables, whatever is at its ends.
        (
            "SELECT $this { $this ex:p?/ex:q? ex:a }",
            "ex:b ex:p ex:c .",
            "ex:a ex:other 1 .",
            vec![],
            vec!["ex:a"],
        ),
        (
            "SELECT $this { ex:d ex:p?/ex:q*/ex:r? ex:d }",
            "ex:b ex:p ex:c .",
            "ex:c ex:other ex:d .",
            vec![],
            vec!["ex:a"],
        ),
        // OPTIONAL finds a ?y that the pattern after it does not accept.
        (
            "SELECT $this ?value { $this ex:p ?value OPTIONAL { ?z ex:q ?y } $this ex:r ?y }",
            "ex:a ex:p 2 ; ex:r 5 .",
            "ex:z ex:q 6 .",
            vec![two],
            vec![],
        ),
        // The same in a group of its own, for the pattern before it.
        (
            "SELECT $this ?value { $this ex:p ?value { $this ex:r ?w OPTIONAL { ?z ex:q ?value } } }",
            "ex:a ex:p 2 ; ex:r 5 .",
            "ex:z ex:q 6 .",
            vec![two],
            vec![],
        ),
        // And where only one of two branches before it binds the variable.
        (
            "SELECT $this ?value { $this ex:p ?value { { $this ex:s ?value } UNION { $this ex:r ?w }
               OPTIONAL { ?z ex:q ?value } } }",
            "ex:a ex:p 2 ; ex:r 5 .",
            "ex:z ex:q 6 .",
            vec![two],
            vec![],
        ),
        // One branch does not bind ?x.
        (
            "SELECT $this { { $this ex:p ?x } UNION { $this ex:r ?w } ?x ex:q ?y }",
            "ex:a ex:r 5 .",
            "ex:z ex:q 6 .",
            vec![],
            vec!["ex:a"],
        ),
        // The engine starts at the end with fewer edges, so the order of solutions follows edges
        // that the query does not match. No result does.
        (
            "SELECT $this ?value { ex:k ex:has ?i . ?i ex:v ?value . $this ex:w ?value } LIMIT 1",
            "ex:k ex:has ex:i1 , ex:i2 . ex:i1 ex:v 2 . ex:i2 ex:v 1 . ex:a ex:w 1 , 2 , 3 .",
            "ex:k ex:other 1 , 2 , 3 .",
            vec![one],
            vec![one],
        ),
        (
            "SELECT $this (SAMPLE(?v) AS ?value) { ex:k ex:has ?i . ?i ex:v ?v . $this ex:w ?v } GROUP BY $this",
            "ex:k ex:has ex:i1 , ex:i2 . ex:i1 ex:v 2 . ex:i2 ex:v 1 . ex:a ex:w 1 , 2 , 3 .",
            "ex:k ex:other 1 , 2 , 3 .",
            vec![two],
            vec![two],
        ),
        (
            "SELECT $this ?value { $this ex:w ?w { SELECT $this ?value { ex:k ex:has ?i .
               ?i ex:v ?value . $this ex:w ?value } LIMIT 1 } } GROUP BY $this ?value",
            "ex:k ex:has ex:i1 , ex:i2 . ex:i1 ex:v 2 . ex:i2 ex:v 1 . ex:a ex:w 1 , 2 , 3 .",
            "ex:k ex:other 1 , 2 , 3 .",
            vec![one],
            vec![one],
        ),
        // Terms that are equal for ORDER BY are told apart as well.
        (
            "SELECT $this ?value { $this ex:p ?x . ?x ex:q ?value . ex:fixed ex:r ?value } LIMIT 1",
            &days,
            unrelated,
            vec![day],
            vec![day],
        ),
        (
            "SELECT $this ?value { $this ex:p ?x . ?x ex:q ?value . ex:fixed ex:r ?value }
               ORDER BY DESC(?value) LIMIT 1",
            &day_terms,
            unrelated,
            vec![&day_id],
            vec![&day_id],
        ),
        (
            "SELECT $this (SAMPLE(?v) AS ?value) { $this ex:p [ ex:q ?v ] . ex:fixed ex:r ?v } GROUP BY $this",
            &days,
            unrelated,
            vec![day],
            vec![day],
        ),
        (
            "SELECT $this (MIN(?v) AS ?value) { $this ex:p ?x . ?x ex:q ?v . ex:fixed ex:r ?v } GROUP BY $this",
            &days,
            unrelated,
            vec![day],
            vec![day],
        ),
        (
            "SELECT $this (MAX(?v) AS ?value) { $this ex:p ?x . ?x ex:q ?v . ex:fixed ex:r ?v } GROUP BY $this",
            &day_terms,
            unrelated,
            vec![&stamp_id],
            vec![&stamp_id],
        ),
    ] {
        let s = shapes(&format!(
            "{VOC} ex:S sh:targetNode ex:a ; sh:sparql [ sh:prefixes ex:voc ; sh:select \"\"\"{query}\"\"\" ] ."
        ));
        let mut g = Graph::new_multi(true);
        load(&mut g, data);
        let v = Validator::build_with(&g.commit(""), &s, UpdatePolicy::Dynamic, None).unwrap();
        let values = |v: &Validator| -> Vec<String> {
            let of = |r: &ValidationResult| r.value().unwrap().replace(EX, "ex:");
            v.results().iter().map(of).collect()
        };
        let strings = |of: &[&str]| -> Vec<String> { of.iter().map(|s| s.to_string()).collect() };
        assert_eq!(values(&v), before, "{query}");
        load(&mut g, &format!("{data} {added}"));
        let v = v.at(&g.commit("")).unwrap();
        assert_eq!((v.mode(), values(&v)), (UpdateMode::Incremental, strings(&after)), "{query}");
        check_equal_to_fresh(&v, query);
        load(&mut g, data);
        let v = v.at(&g.commit("")).unwrap();
        assert_eq!((v.mode(), values(&v)), (UpdateMode::Incremental, strings(&before)), "{query}");
        check_equal_to_fresh(&v, query);
    }
}

/// A triple term of so many levels.
fn nested(levels: usize) -> String {
    (0..levels).fold("ex:o".into(), |o, _| format!("<<( ex:s ex:p {o} )>>"))
}

/// A query can fail on an edge that no solution needs, for example in a branch of a `UNION` that joins
/// nothing. Whatever it says about a new version, an update says as well.
#[test]
fn updates_fail_where_a_query_of_a_new_validation_does() {
    // Each of them reads `ex:q` without the value that ?x has beside it, and puts one or two triple
    // terms around what it finds.
    let one = "?x ex:q ?o . BIND(TRIPLE(?x, ex:t, ?o) AS ?t)";
    let two = "?x ex:q ?o . BIND(TRIPLE(?x, ex:t, ?o) AS ?t) BIND(<<( ex:s ex:t ?t )>> AS ?u)";
    let around = [
        "{ PART } UNION { ?x ex:other ?o } $this ex:r ?x",
        "{ ?x ex:other ?o } UNION { PART } $this ex:r ?x",
        "$this ex:r ?x { ?x ex:other ?o } UNION { PART }",
        "$this ex:r ?x OPTIONAL { { PART } UNION { ?x ex:other ?o } }",
        "$this ex:r ?x { SELECT $this ?x { PART } }",
        "$this ex:r ?w FILTER NOT EXISTS { { PART } UNION { ?x ex:other ?o } ?w ex:r ?x }",
    ];
    // A step that may be empty asks for the nodes of the graph, which any edge can tell.
    let empty = "?x ex:q? ?o";
    for (part, levels) in [(one, 64), (two, 63), (empty, 65)] {
        for query in around.map(|q| q.replace("PART", part)) {
            let s = shapes(&format!(
                "{VOC} ex:S sh:targetNode ex:a ; sh:sparql [ sh:prefixes ex:voc ; sh:select \"SELECT $this {{ {query} }}\" ] ."
            ));
            let mut g = Graph::new_multi(true);
            load(&mut g, "ex:a ex:r ex:x .");
            let start = g.commit("");
            let deep = |levels: usize| {
                let mut g = start.branch();
                load(
                    &mut g,
                    &format!("ex:a ex:r ex:x . ex:y ex:q {} .", nested(levels)),
                );
                g.commit("a deep term")
            };
            let bad = |p: &str| {
                let mut g = start.branch();
                toggle(&mut g, [&ex("y"), "bad", &ex(p)]);
                g.commit("an edge that is no triple")
            };
            for policy in [UpdatePolicy::Dynamic, UpdatePolicy::Conservative] {
                let build = |s2: &Snapshot| Validator::build_with(s2, &s, policy, None);
                let v = build(&start).unwrap();
                let fails = if part == empty {
                    bad("s")
                } else {
                    deep(levels)
                };
                for version in [fails, bad("q")] {
                    let expected = build(&version).unwrap_err();
                    assert_eq!(v.at(&version).unwrap_err(), expected, "{query}");
                }
                // One level less, and an edge that no query asks for.
                let fine = if part == empty { None } else { Some(bad("s")) };
                for version in fine.into_iter().chain([deep(levels - 1)]) {
                    let next = v.at(&version).unwrap();
                    assert_eq!(next.mode(), UpdateMode::Incremental, "{query}");
                    check_equal_to_fresh(&next, &query);
                }
            }
            if part == empty {
                continue;
            }
            // The entailments of a graph with such a term.
            let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
            let entail = |s2: &Snapshot| {
                let r = Reasoner::build_with(s2, Profile::Rdfs, options).unwrap();
                Validator::from_reasoner(&r, &s, UpdatePolicy::Dynamic)
            };
            let version = deep(levels);
            let expected = entail(&version).unwrap_err();
            assert_eq!(
                entail(&start).unwrap().at(&version).unwrap_err(),
                expected,
                "{query}"
            );
        }
    }
}

#[test]
fn an_edge_that_a_query_may_fail_on_stays_a_reason_to_validate_everything() {
    // The two patterns are matched from the end with fewer edges, whatever their predicates are. From
    // ex:c the query comes to the edge that is no triple.
    let s = shapes(&format!(
        "{VOC} ex:S sh:targetNode ex:a ; sh:sparql [ sh:prefixes ex:voc ; sh:select
           \"SELECT $this {{ $this ex:p ?x . ?x ex:q ex:c }}\" ] ."
    ));
    let build = |s2: &Snapshot| Validator::build_with(s2, &s, UpdatePolicy::Dynamic, None);
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:a ex:p ex:x , ex:y . ex:x ex:q ex:c .");
    toggle(&mut g, ["bad", &ex("c"), &ex("q")]);
    let v = build(&g.commit("not read")).unwrap();
    assert_eq!(v.result_count(), 1);
    let add = |g: &mut Graph, s: &str| toggle(g, [&ex(s), &ex("z"), &ex("other")]);
    add(&mut g, "b");
    let same = v.at(&g.commit("another node")).unwrap();
    let reason = same.stats().reason.clone().unwrap();
    assert!(
        reason.starts_with("a query can fail wherever it is evaluated: 1 of the edges"),
        "{reason}"
    );
    check_equal_to_fresh(&same, "with an edge that is no triple");
    add(&mut g, "a");
    let other_way = g.commit("more edges from ex:a");
    let expected = build(&other_way).unwrap_err();
    assert_eq!(same.at(&other_way).unwrap_err(), expected);
    // Once the edge is gone nothing can fail, and updates look at the changes alone again.
    toggle(&mut g, ["bad", &ex("c"), &ex("q")]);
    let good = same.at(&g.commit("RDF alone")).unwrap();
    assert_eq!(
        (good.mode(), good.result_count()),
        (UpdateMode::Incremental, 1)
    );
    check_equal_to_fresh(&good, "without the edge");
    add(&mut g, "x");
    let next = good.at(&g.commit("another node")).unwrap();
    assert_eq!(next.mode(), UpdateMode::Incremental);
}

/// With a constant or a parameter at the limit of nesting, a query fails on data without such a term.
#[test]
fn a_query_with_a_term_at_the_limit_of_nesting_may_fail_on_any_data() {
    let arm = |term: &str| {
        format!(
            "{{ ?x ex:q ?o . BIND(TRIPLE(?x, ex:t, {term}) AS ?t) }} UNION {{ ?x ex:other ?o }} $this ex:r ?x"
        )
    };
    for levels in [63, 64] {
        let deep = nested(levels);
        let constant = format!(
            "ex:S sh:targetNode ex:a ; sh:sparql [ sh:prefixes ex:voc ; sh:select \"SELECT $this {{ {} }}\" ] .",
            arm(&deep)
        );
        let parameter = format!(
            "ex:S sh:targetNode ex:a ; ex:term {deep} . ex:Of a sh:ConstraintComponent ;
               sh:parameter [ sh:path ex:term ] ; sh:nodeValidator [ a sh:SPARQLSelectValidator ;
                 sh:prefixes ex:voc ; sh:select \"SELECT $this {{ {} }}\" ] .",
            arm("$term")
        );
        for shape in [constant, parameter] {
            let shapes = shapes(&format!("{VOC} {shape}"));
            let mut g = Graph::new_multi(true);
            load(&mut g, "ex:a ex:r ex:x .");
            let v = Validator::build_with(&g.commit(""), &shapes, UpdatePolicy::Dynamic, None);
            load(&mut g, "ex:a ex:r ex:x . ex:y ex:q 1 .");
            let next = g.commit("");
            let moved = v.unwrap().at(&next);
            if levels == 64 {
                let fresh = Validator::build(&next, &shapes).unwrap_err();
                assert_eq!(moved.unwrap_err(), fresh);
            } else {
                assert_eq!(moved.unwrap().mode(), UpdateMode::Incremental);
            }
        }
    }
}

/// What the rules for queries say about the syntax of SPARQL 1.2, and what it reads.
#[test]
fn queries_may_have_the_syntax_of_sparql_1_2() {
    let shape = |query: &str| {
        let query = format!("PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> {query}");
        let ttl = format!(
            "{PREFIXES}{VOC} ex:S sh:targetNode ex:a ; sh:path ex:p ; sh:sparql [ sh:prefixes ex:voc ;
               sh:select \"\"\"{query}\"\"\" ] ."
        );
        Shapes::parse(&ttl, Format::Turtle, None)
    };
    let elsewhere = "uses $PATH elsewhere than as the predicate of a triple pattern";
    for (query, why) in [
        ("SELECT $this { $this $PATH ?o {| ex:by ?x |} }", elsewhere),
        ("SELECT $this { << $this $PATH ?o >> ex:by ?x }", elsewhere),
        (
            "SELECT $this { ?r rdf:reifies <<( $this $PATH ?o )>> }",
            elsewhere,
        ),
        (
            "SELECT $this { BIND(TRIPLE($this, ex:p, 1) AS $this) }",
            "assigns the pre-bound",
        ),
        (
            "SELECT $this { $this ex:p ?o SERVICE ex:s { ?s ?p ?o } }",
            "SERVICE",
        ),
        (
            "SELECT $this { $this ex:p ?o SERVICE SILENT ex:s { ?s ?p ?o } }",
            "SERVICE",
        ),
        (
            "SELECT $this { { SELECT ?o { << $this ex:p ?o >> ex:by ?x } } }",
            "return the pre-bound",
        ),
        (
            "SELECT ?t { BIND(<<( $this ex:p 1 )>> AS ?t) }",
            "does not select $this",
        ),
    ] {
        let e = shape(query).unwrap_err().to_string();
        assert!(e.contains(why), "{query}: {e}");
    }
    // One annotation has a reifier with a name, which is a node of the data graph. The other one is
    // stored as attributes of the edge.
    let mut g = Graph::new_multi(true);
    let doc = "ex:a ex:p 1 ~ ex:r {| ex:by ex:b |} . ex:a ex:p 2 {| ex:by ex:b |} .
        ex:a ex:p 3 {| ex:since 2019 |} .";
    load(&mut g, doc);
    let data = g.commit("");
    for (query, values) in [
        (
            "VERSION \"1.2\" SELECT $this ?value { $this ex:p ?value {| ex:by ex:b |} }",
            vec!["1", "2"],
        ),
        (
            "SELECT $this ?value { << $this ex:p ?value ~ ex:r >> ex:by ?x }",
            vec!["1"],
        ),
        (
            "SELECT $this ?value { $this ex:p ?value {| ex:since ?year |} }",
            vec![],
        ),
        (
            "SELECT $this ?value { ?r rdf:reifies ?t FILTER(SUBJECT(?t) = $this) BIND(OBJECT(?t) AS ?value) }",
            vec!["1", "2"],
        ),
    ] {
        let v = Validator::build(&data, &shape(query).unwrap()).unwrap();
        let found = v
            .results()
            .iter()
            .map(|r| r.value().unwrap().to_string())
            .collect::<Vec<_>>();
        let integer = |n: &&str| format!("\"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>");
        assert_eq!(
            found,
            values.iter().map(integer).collect::<Vec<_>>(),
            "{query}"
        );
    }
}

/// `stats().work` has an evaluation of a query and the triples that it matched, no more than were
/// needed, and it follows from the content.
#[test]
fn the_work_of_queries_is_counted() {
    const N: usize = 3000;
    let mut people: Vec<String> = (0..N)
        .map(|i| {
            format!(
                "ex:n{i} a ex:Person ; ex:age {} . ex:hub ex:knows ex:n{i} . ",
                i % 90
            )
        })
        .collect();
    let mut g = Graph::new_multi(true);
    load(&mut g, &(people.concat() + "ex:limit ex:max 100 ."));
    let data = g.commit("");
    // The same triples in another order and with a history.
    people.reverse();
    let mut other = Graph::new_multi(true);
    load(&mut other, &people[..N / 2].concat());
    other.commit("half");
    load(&mut other, &(people.concat() + "ex:limit ex:max 100 ."));
    let other = other.commit("all");
    let shape = |target: &str, query: &str| {
        shapes(&format!(
            "{VOC} ex:S {target} ; sh:sparql [ sh:prefixes ex:voc ; sh:select \"{query}\" ] ."
        ))
    };
    let work = |shapes: &Shapes| {
        let [a, b] = [&data, &other].map(|data| Validator::build(data, shapes).unwrap());
        assert_eq!((a.results(), a.stats().work), (b.results(), b.stats().work));
        a.stats().work
    };
    let hub = "sh:targetNode ex:hub";
    // Everybody is looked at once, and the first acquaintance says that there is one.
    let all = work(&shape(
        hub,
        "SELECT $this (COUNT(?x) AS ?value) { $this ex:knows ?x } GROUP BY $this",
    ));
    assert!((N as u64..N as u64 + 10).contains(&all), "{all}");
    let some = work(&shape(
        hub,
        "SELECT $this { FILTER EXISTS { $this ex:knows ?x } }",
    ));
    assert!(some < 200, "{some}");
    let ask = shapes(
        "ex:S sh:targetNode ex:hub ; ex:who true . ex:C a sh:ConstraintComponent ; sh:parameter [ sh:path ex:who ] ;
           sh:validator [ a sh:SPARQLAskValidator ;
             sh:ask \"PREFIX ex: <http://example.org/> ASK { $value ex:knows ?x }\" ] .",
    );
    assert!(work(&ask) < 200, "{}", work(&ask));
    // The limit concerns everybody. An update evaluates the query for each, like a new validation.
    let person = "sh:targetClass ex:Person";
    let limited = shape(
        person,
        "SELECT $this { $this ex:age ?a . ex:limit ex:max ?max FILTER(?a > ?max) }",
    );
    let v = Validator::build_with(&data, &limited, UpdatePolicy::Dynamic, None).unwrap();
    let fresh = v.stats().work;
    // For each person an evaluation and two matches, and the edges to the class are read for its
    // instances and for its subclasses.
    assert!(
        (5 * N as u64..5 * N as u64 + 10).contains(&fresh),
        "{fresh}"
    );
    people.reverse();
    load(&mut g, &(people.concat() + "ex:limit ex:max 80 ."));
    let moved = v.at(&g.commit("a lower limit")).unwrap();
    assert_eq!(
        (moved.mode(), moved.result_count()),
        (UpdateMode::Incremental, N / 90 * 9)
    );
    // Whether each is a focus node takes a look at its two triples in both versions.
    let st = moved.stats();
    assert_eq!(st.validated_focus_nodes, N as u64);
    assert!(
        (fresh + 4 * N as u64 - 10..fresh + 4 * N as u64 + 10).contains(&st.work),
        "{st:?}"
    );
    check_equal_to_fresh(&moved, "a lower limit");
    // One age concerns one person.
    load(
        &mut g,
        &(people.concat().replacen("ex:age 0 ", "ex:age 99 ", 1) + "ex:limit ex:max 80 ."),
    );
    let moved = moved.at(&g.commit("one age")).unwrap();
    assert_eq!(
        (moved.mode(), moved.result_count()),
        (UpdateMode::Incremental, N / 90 * 9 + 1)
    );
    assert!(moved.stats().work < 20, "{:?}", moved.stats());
    check_equal_to_fresh(&moved, "one age");
}

/// Triple terms (SPARQL 1.2) in the queries of shapes: a pattern with one has no path to the focus
/// node, so a change of any triple that it can match concerns every focus node.
#[test]
fn updates_follow_triple_terms_in_queries() {
    let query = "SELECT $this ?value { ?r rdf:reifies <<( $this ex:p ?value )>> . ?r ex:source ?s
        FILTER NOT EXISTS { ?t rdf:reifies <<( ?s ex:trusted true )>> . ?t ex:by $this } }";
    let s = shapes(&format!(
        "{VOC} ex:S sh:targetSubjectsOf ex:p ; sh:sparql [ sh:prefixes ex:voc ; sh:select \"\"\"PREFIX rdf:
           <http://www.w3.org/1999/02/22-rdf-syntax-ns#> {query}\"\"\" ] ."
    ));
    let pool = [
        "ex:a ex:p 1 .",
        "ex:a ex:p 2 .",
        "ex:b ex:p 1 .",
        "ex:r rdf:reifies <<( ex:a ex:p 1 )>> .",
        "ex:r rdf:reifies <<( ex:b ex:p 1 )>> .",
        "ex:q rdf:reifies <<( ex:a ex:p 2 )>> .",
        "ex:r ex:source ex:s .",
        "ex:q ex:source ex:s .",
        "ex:q ex:source ex:other .",
        "ex:t rdf:reifies <<( ex:s ex:trusted true )>> .",
        "ex:t ex:by ex:a .",
        "ex:t ex:by ex:b .",
    ];
    let mut rng = Rng(0x12);
    let mut chosen: BTreeSet<usize> = BTreeSet::new();
    let mut g = Graph::new_multi(true);
    let build = |s: &Snapshot, shapes: &Shapes| {
        Validator::build_with(s, shapes, UpdatePolicy::Dynamic, None).unwrap()
    };
    let mut v = build(&g.commit(""), &s);
    let (mut results, mut changed) = (0, 0);
    for step in 0..300 {
        let i = rng.below(pool.len());
        if !chosen.remove(&i) {
            chosen.insert(i);
        }
        let ttl: String = chosen
            .iter()
            .map(|&i| pool[i])
            .collect::<Vec<_>>()
            .join(" ");
        let prefix = "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> ";
        load(&mut g, &format!("{prefix}{ttl}"));
        let before = v.results();
        v = v.at(&g.commit("")).unwrap();
        assert_eq!(v.mode(), UpdateMode::Incremental);
        check_equal_to_fresh(&v, &format!("step {step}: {ttl}"));
        // By hand: who says something with a source that they do not trust.
        let has = |t: &str| {
            pool.iter()
                .position(|x| *x == t)
                .is_some_and(|i| chosen.contains(&i))
        };
        let mut expected = 0;
        for (x, n, r) in [("a", 1, "r"), ("b", 1, "r"), ("a", 2, "q")] {
            if !(has("ex:a ex:p 1 .") || has("ex:a ex:p 2 .")) && x == "a"
                || !has("ex:b ex:p 1 .") && x == "b"
            {
                continue;
            }
            if has(&format!("ex:{r} rdf:reifies <<( ex:{x} ex:p {n} )>> .")) {
                let trusted = has("ex:t rdf:reifies <<( ex:s ex:trusted true )>> .")
                    && has(&format!("ex:t ex:by ex:{x} ."));
                expected += usize::from(has(&format!("ex:{r} ex:source ex:s .")) && !trusted);
                expected += usize::from(has(&format!("ex:{r} ex:source ex:other .")));
            }
        }
        assert_eq!(v.result_count(), expected, "step {step}: {ttl}");
        results += v.result_count();
        changed += usize::from(before != v.results());
    }
    assert!(results > 100 && changed > 40, "{results}, {changed}");
}

#[test]
fn component_queries_read_their_own_fixed_shapes_graph() {
    let definitions = r#"
        ex:Check a sh:ConstraintComponent ;
            sh:parameter [ sh:path ex:allowed ] ;
            sh:nodeValidator [ a sh:SPARQLSelectValidator ;
                sh:select """PREFIX ex: <http://example.org/>
                    SELECT $this ($currentShape AS ?value) WHERE {
                        GRAPH $shapesGraph { $currentShape ex:allowed ?expected }
                        $this ex:actual ?actual
                        FILTER (?expected = $allowed && ?actual != ?expected)
                    }""" ] .
        _:rule a sh:NodeShape ; sh:targetNode ex:a ; ex:allowed 1 .
    "#;
    let rules = shapes(definitions);
    let mut data = Graph::new_multi(true);
    load(&mut data, "ex:a ex:actual 1 .");
    let one = data.commit("allowed");
    load(&mut data, "ex:a ex:actual 2 .");
    let two = data.commit("also forbidden");
    data.remove_parallel_edge(
        &ex("a"),
        "\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        &ex("actual"),
    )
    .unwrap();
    let three = data.commit("allowed again");
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        let before = Validator::build_with(&one, &rules, policy, None).unwrap();
        assert!(before.conforms());
        let after = before.at(&two).unwrap();
        check_equal_to_fresh(&after, "value added");
        assert_eq!(after.result_count(), 1);
        let result = &after.results()[0];
        assert_eq!(result.value(), Some(result.source_shape()));
        assert!(result.source_shape().starts_with("_:"));
        let restored = after.at(&three).unwrap();
        assert!(restored.conforms());
        check_equal_to_fresh(&restored, "value removed");
    }
}

#[test]
fn a_named_shapes_graph_stays_fixed_when_the_data_has_the_same_name() {
    let mut g = Graph::new_multi(true);
    let load_graph = |g: &mut Graph, body: &str| {
        rdf::load_into(
            g,
            &format!("{PREFIXES} ex:g {{ {body} }}"),
            Format::TriG,
            &ParseOptions::default(),
        )
        .unwrap();
    };
    load_graph(
        &mut g,
        r#"
        ex:S sh:targetNode ex:a ; ex:allowed ex:x ;
            sh:sparql [ sh:select """PREFIX ex: <http://example.org/>
                SELECT $this ?value WHERE {
                    FILTER ($shapesGraph = ex:g)
                    $this ex:p ?value
                    FILTER NOT EXISTS { GRAPH $shapesGraph { $currentShape ex:allowed ?value } }
                }""" ] .
        ex:a ex:p ex:x .
    "#,
    );
    let original = g.commit("one graph for both");
    let graph = Graphs::named(&ex("g")).unwrap();
    let rules = Shapes::from_snapshot_graphs(&original, &graph).unwrap();
    load_graph(&mut g, "ex:S ex:allowed ex:y . ex:a ex:p ex:y .");
    let changed = g.commit("the data alone allows y");
    for policy in [UpdatePolicy::Conservative, UpdatePolicy::Dynamic] {
        let start = Validator::build_on(&original, &graph, &rules, policy).unwrap();
        assert!(start.conforms());
        let moved = start.at(&changed).unwrap();
        check_equal_to_fresh(&moved, "same graph name");
        assert_eq!(moved.result_count(), 1);
        assert_eq!(moved.results()[0].value(), Some(ex("y").as_str()));
        let new_rules = Shapes::from_snapshot_graphs(&changed, &graph).unwrap();
        let current = Validator::build_on(&changed, &graph, &new_rules, policy).unwrap();
        assert!(current.conforms());
        assert!(matches!(
            moved.changes(&current),
            Err(Error::IndexMismatch(_))
        ));
    }
}

#[test]
fn queries_read_the_data_graph_and_nothing_else() {
    let shapes = shapes(&format!(
        "{VOC} ex:S sh:targetNode ex:a ; sh:sparql ex:Triples , ex:Graphs .
         ex:Triples sh:select \"SELECT $this ?value {{ ?value ?p ?o }}\" .
         ex:Graphs sh:select \"SELECT $this ?value {{ GRAPH ?value {{ ?s ?p ?o }} }}\" ."
    ));
    let mut g = Graph::new_multi(true);
    let trig = "@prefix ex: <http://example.org/> . @prefix a: <http://example.org/attr#> .
        ex:a ex:p ex:b {| ex:since 2019 |} . ex:g { ex:a ex:p ex:b . ex:c ex:p ex:d } ex:h { ex:e ex:p 1 }";
    rdf::load_into(&mut g, trig, Format::TriG, &ParseOptions::default()).unwrap();
    let data = g.commit("");
    let subjects = |graphs: &[Option<&str>]| -> Vec<String> {
        let graphs = Graphs::union(graphs.iter().copied()).unwrap();
        let v = Validator::build_on(&data, &graphs, &shapes, UpdatePolicy::Dynamic).unwrap();
        let of = |r: &ValidationResult| r.value().unwrap().replace(EX, "");
        v.results().iter().map(of).collect()
    };
    let (g, h) = (ex("g"), ex("h"));
    // A triple of two graphs is one, an annotation is no triple, and no graph has a name.
    assert_eq!(subjects(&[None]), ["a"]);
    assert_eq!(subjects(&[Some(&g)]), ["a", "c"]);
    assert_eq!(subjects(&[None, Some(&g)]), ["a", "c"]);
    assert_eq!(subjects(&[Some(&g), Some(&h)]), ["a", "c", "e"]);
    assert_eq!(subjects(&[None, Some(&g), Some(&h)]), ["a", "c", "e"]);
}

/// However a pattern reads triples, it finds those of a selection of graphs as if they stood in one,
/// asserted or entailed.
#[test]
fn queries_read_selected_graphs_as_one_graph() {
    let ways = [
        "$this (?p AS ?path) ?value { $this ?p ?value }",
        "$this (?p AS ?path) ?value { ?value ?p $this }",
        "$this (?p AS ?path) (?o AS ?value) { ?s ?p ?o }",
        "$this ?value { $this ex:p ?value }",
        "$this ?value { ?value ex:p $this }",
        "$this ?value { ?s ex:p ?value }",
        "$this (?p AS ?path) { $this ?p ex:c }",
        "$this { $this ex:q ex:c }",
        "$this ?value { $this ex:p+ ?value }",
        "$this ?value { $this a ?value }",
    ];
    let queries: String = ways
        .iter()
        .enumerate()
        .map(|(i, q)| format!("ex:Q{i} sh:prefixes ex:voc ; sh:select \"SELECT {q}\" .\n"))
        .collect();
    let all = (0..ways.len()).map(|i| format!("ex:Q{i}"));
    let all = all.collect::<Vec<_>>().join(" , ");
    let shapes = shapes(&format!(
        "{VOC} ex:S sh:targetNode ex:a , ex:b , ex:c ; sh:sparql {all} .\n{queries}"
    ));
    let nodes = ["a", "b", "c", "d"].map(ex);
    let predicates = [ex("p"), ex("q"), ex("z"), rdf::RDF_TYPE.to_string()];
    let names = [None, Some(ex("g1")), Some(ex("g2"))];
    let selections: [&[usize]; 5] = [&[0], &[1], &[0, 1], &[1, 2], &[0, 1, 2]];
    let mut rng = Rng(0x05E1_EC7E_D061_A9A5);
    let mut results = 0;
    for case in 0..40 {
        let mut model: [BTreeSet<Triple>; 3] = Default::default();
        for _ in 0..12 {
            let [s, o] = [(); 2].map(|_| nodes[rng.below(4)].clone());
            model[rng.below(3)].insert((s, predicates[rng.below(4)].clone(), o));
        }
        // Classes, so that something follows.
        let sub = "http://www.w3.org/2000/01/rdf-schema#subClassOf".to_string();
        model[case % 3].insert((ex("c"), sub, ex("d")));
        let quads: String = model
            .iter()
            .zip(&names)
            .map(|(triples, name)| match name {
                None => ntriples(triples),
                Some(g) => ntriples(triples).replace(" .\n", &format!(" <{g}> .\n")),
            })
            .collect();
        let data = rdf::parse(&quads, Format::NQuads, &ParseOptions::default(), "").unwrap();
        for graphs in selections {
            let union = graphs.iter().flat_map(|&i| model[i].clone()).collect();
            let one = commit(&Graph::new_multi(true).commit(""), &union, "");
            let graphs = Graphs::union(graphs.iter().map(|&i| names[i].as_deref())).unwrap();
            let reasoner = |s: &Snapshot, graphs: &Graphs| {
                let r = Reasoner::build_on(s, graphs, Profile::Rdfs, DatalogOptions::new());
                Validator::from_reasoner(&r.unwrap(), &shapes, UpdatePolicy::Dynamic).unwrap()
            };
            let default = Graphs::default();
            for (found, expected) in [
                (
                    Validator::build_on(&data, &graphs, &shapes, UpdatePolicy::Dynamic).unwrap(),
                    Validator::build(&one, &shapes).unwrap(),
                ),
                (reasoner(&data, &graphs), reasoner(&one, &default)),
            ] {
                let what = format!("case {case}, {graphs:?}\n{quads}");
                assert_eq!(found.results(), expected.results(), "{what}");
                results += found.result_count();
            }
        }
    }
    assert!(results > 10_000, "{results}");
}

/// The queries of a validation of entailments see what follows from all graphs of the reasoner, and
/// neither the other graphs nor the marks that writing entailments down leaves.
#[test]
fn queries_read_what_a_reasoner_entails_from_its_graphs() {
    let shapes = shapes(&format!(
        "{VOC} ex:S sh:targetClass ex:Person ; sh:sparql ex:Untitled , ex:Marked , ex:Named .
         ex:Untitled sh:prefixes ex:voc ; sh:select \"\"\"SELECT $this ?value {{ $this ex:teaches ?value .
           ?value a ex:Course FILTER NOT EXISTS {{ ?value ex:title ?title }} }}\"\"\" .
         ex:Marked sh:select \"SELECT $this ?value {{ ?value ?says <<( $this ?p ?o )>> }}\" .
         ex:Named sh:select \"SELECT $this ?value {{ GRAPH ?value {{ $this ?p ?o }} }}\" ."
    ));
    let doc = |data: &str| {
        let onto = "ex:teaches rdfs:domain ex:Person ; rdfs:range ex:Course .";
        let eve = "ex:eve a ex:Person ; ex:teaches ex:law . ex:law a ex:Course .";
        format!("{PREFIXES} <urn:onto> {{ {onto} }} <urn:data> {{ {data} }} {eve}")
    };
    let mut g = Graph::new_multi(true);
    let mut commit = |data: &str| {
        rdf::load_into(&mut g, &doc(data), Format::TriG, &ParseOptions::default()).unwrap();
        g.commit("")
    };
    let first = commit("ex:ann ex:teaches ex:logic , ex:sets . ex:sets ex:title 'Sets' .");
    let graphs = Graphs::union([Some("urn:onto"), Some("urn:data")]).unwrap();
    let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
    let reasoner = Reasoner::build_on(&first, &graphs, Profile::Rdfs, options).unwrap();
    let mut v = Validator::from_reasoner(&reasoner, &shapes, UpdatePolicy::Dynamic).unwrap();
    let untitled = |v: &Validator| -> Vec<String> {
        let of = |r: &ValidationResult| format!("{} {}", r.focus_node(), r.value().unwrap());
        v.results().iter().map(|r| of(r).replace(EX, "")).collect()
    };
    assert_eq!(untitled(&v), ["ann logic"]);
    check_equal_to_materialized(&v, "first");
    for (data, expected) in [
        (
            "ex:ann ex:teaches ex:logic , ex:sets .",
            vec!["ann logic", "ann sets"],
        ),
        (
            "ex:ann ex:teaches ex:sets . ex:bob ex:teaches ex:logic . ex:logic ex:title 'Logic' .",
            vec!["ann sets"],
        ),
        ("ex:bob ex:teaches ex:logic .", vec!["bob logic"]),
    ] {
        v = v.at(&commit(data)).unwrap();
        assert_eq!(
            (v.mode(), untitled(&v)),
            (
                UpdateMode::Incremental,
                expected.iter().map(|s| s.to_string()).collect()
            )
        );
        check_equal_to_materialized(&v, data);
    }
    // The entailment that bob is a person joins an edge that weighs less than a triple.
    let (bob, person) = (ex("bob"), ex("Person"));
    let none = Vec::<(&str, Value)>::new();
    let mut g = v.snapshot().branch();
    g.add_parallel_edge(&bob, &person, Some("urn:route urn:costs"), 0, none)
        .unwrap();
    let reasoner = v.reasoner().unwrap().at(&g.commit("a route")).unwrap();
    let v = Validator::from_reasoner(&reasoner, &shapes, UpdatePolicy::Dynamic).unwrap();
    assert_eq!(untitled(&v), ["bob logic"]);
}

/// Keys of parallel edges that begin like the triples of `urn:q` or have the text of the literal `"q"`,
/// each with the graph of its triple if it is one.
const KEYS_OF_Q: [(&str, Option<Option<&str>>); 7] = [
    ("urn:q", Some(None)),
    ("urn:q urn:g", Some(Some("urn:g"))),
    ("urn:q urn:h", Some(Some("urn:h"))),
    ("urn:q ", None),
    ("urn:q \"g\"", None),
    ("\"q\"", None),
    ("\"q\" urn:g", None),
];

/// Queries read the edges that are triples of the selected graphs, whether they look for them from a
/// node or by a predicate, whatever the other parallel edges between the same nodes are called.
#[test]
fn queries_find_the_triples_of_the_selected_graphs_by_their_keys() {
    let shapes = shapes(
        "ex:Without a sh:ConstraintComponent ; sh:parameter [ sh:path ex:without ] ;
           sh:validator [ a sh:SPARQLAskValidator ; sh:ask \"ASK { FILTER NOT EXISTS { ?s $without ?o } }\" ] .
         ex:WithoutOne a sh:ConstraintComponent ; sh:parameter [ sh:path ex:withoutOne ] ;
           sh:validator [ a sh:SPARQLAskValidator ;
             sh:ask \"ASK { FILTER NOT EXISTS { $this $withoutOne ?o } }\" ] .
         ex:value sh:targetNode <urn:x> ; sh:sparql [ sh:select \"SELECT $this ?value { $this <urn:q> ?value }\" ] .
         ex:known sh:targetNode <urn:x> ; sh:sparql [ sh:select \"SELECT $this { $this <urn:q> <urn:o> }\" ] .
         ex:any sh:targetNode <urn:x> ; ex:without <urn:q> .
         ex:one sh:targetNode <urn:x> ; ex:withoutOne <urn:q> .
         ex:literal sh:targetNode <urn:x> ; ex:without 'q' ; ex:withoutOne 'q' .",
    );
    let selections = [
        vec![None],
        vec![Some("urn:g")],
        vec![None, Some("urn:g")],
        vec![Some("urn:g"), Some("urn:h")],
        vec![None, Some("urn:g"), Some("urn:none")],
    ]
    .map(|graphs| Graphs::union(graphs).unwrap());
    let mut rng = Rng(549);
    let mut g = Graph::new_multi(true);
    g.add_nodes(["urn:x", "urn:o", "urn:y"]).unwrap();
    let first = g.commit("");
    let build = |s: &Snapshot, graphs| {
        Validator::build_on(s, graphs, &shapes, UpdatePolicy::Dynamic).unwrap()
    };
    let mut moved = selections.each_ref().map(|graphs| build(&first, graphs));
    let mut there: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut results = [0; 2];
    for step in 0..400 {
        for _ in 0..1 + rng.below(2) {
            let o = ["urn:o", "urn:o", "urn:y"][rng.below(3)];
            let (key, _) = KEYS_OF_Q[rng.below(7)];
            if there.insert((o, key)) {
                let none = Vec::<(&str, Value)>::new();
                g.add_parallel_edge("urn:x", o, Some(key), 1, none).unwrap();
            } else {
                there.remove(&(o, key));
                g.remove_parallel_edge("urn:x", o, key).unwrap();
            }
        }
        let version = g.commit("");
        for v in &mut moved {
            *v = v.at(&version).unwrap();
            let graph_of = |key: &str| KEYS_OF_Q.iter().find(|(k, _)| *k == key).unwrap().1;
            let selected = |key: &str| graph_of(key).is_some_and(|g| v.graphs().contains(g));
            let ends = there.iter().filter(|(_, key)| selected(key));
            let ends: BTreeSet<&str> = ends.map(|(o, _)| *o).collect();
            let x = Some("urn:x");
            let mut expected: BTreeSet<(String, Option<&str>)> = BTreeSet::new();
            expected.extend(ends.iter().map(|o| (ex("value"), Some(*o))));
            expected.extend(ends.contains("urn:o").then(|| (ex("known"), x)));
            expected.extend((!ends.is_empty()).then(|| (ex("any"), x)));
            expected.extend((!ends.is_empty()).then(|| (ex("one"), x)));
            let what = format!("step {step}, {:?}: {there:?}", v.graphs());
            let found = v.results();
            let found: Vec<(String, Option<&str>)> = found
                .iter()
                .map(|r| (r.source_shape().to_string(), r.value()))
                .collect();
            assert_eq!(found.len(), expected.len(), "{what}: {found:?}");
            assert_eq!(BTreeSet::from_iter(found), expected, "{what}");
            check_equal_to_fresh(v, &what);
            results[usize::from(!expected.is_empty())] += 1;
        }
    }
    assert!(results.iter().all(|&n| n > 100), "{results:?}");
}

#[test]
fn queries_nest_as_deep_as_sparql_allows() {
    // What comes before, what opens a level, the innermost part, what closes a level and what comes
    // after; the levels before the repeated part, and those that one repetition adds.
    let nested = [
        ("SELECT $this { ", "{ ", "$this ex:p ?o", " }", " }", 1, 1),
        (
            "SELECT $this { ",
            "OPTIONAL { ",
            "$this ex:p ?o",
            " }",
            " }",
            1,
            1,
        ),
        (
            "SELECT $this { ",
            "{ $this ex:q ?x } UNION { ",
            "$this ex:p ?o",
            " }",
            " }",
            1,
            1,
        ),
        (
            "SELECT $this { ",
            "FILTER(true && EXISTS { ",
            "$this ex:p ?o",
            " })",
            " }",
            1,
            2,
        ),
        (
            "SELECT $this { ",
            "{ SELECT $this { ",
            "$this ex:p ?o",
            " } GROUP BY $this HAVING (COUNT(*) > 0) ORDER BY SUM(?o) LIMIT 1 }",
            " }",
            1,
            2,
        ),
        (
            "SELECT $this (",
            "true && 1 = 1 + (false || ",
            "1",
            ")",
            " AS ?x) { }",
            0,
            1,
        ),
        (
            "SELECT $this { $this ",
            "^(ex:q?/",
            "^ex:p",
            ")*",
            " ex:a }",
            1,
            1,
        ),
        (
            "SELECT $this { $this ex:p ",
            "[ ex:p ",
            "?y",
            " ]",
            " }",
            1,
            1,
        ),
    ];
    // The stack of WebAssembly, 1 MiB. A build without optimizations needs up to three times as much.
    let mib = if cfg!(debug_assertions) { 3 } else { 1 };
    let test = move || {
        let mut g = Graph::new_multi(true);
        load(&mut g, "ex:a ex:p 1 .");
        let first = g.commit("");
        load(&mut g, "ex:a ex:p 2 .");
        let next = g.commit("");
        for (before, open, inner, close, after, outside, levels) in nested {
            let text =
                |n: usize| [before, &open.repeat(n), inner, &close.repeat(n), after].concat();
            let shape = |n: usize| {
                let ttl = format!(
                    "{PREFIXES}{VOC} ex:S sh:targetNode ex:a ; sh:sparql [ sh:prefixes ex:voc ;
                       sh:select \"{}\" ] .",
                    text(n)
                );
                Shapes::parse(&ttl, Format::Turtle, None)
            };
            let deepest = (128 - outside) / levels;
            let s = shape(deepest).unwrap_or_else(|e| panic!("{open}: {e}"));
            let v = Validator::build_with(&first, &s, UpdatePolicy::Dynamic, None).unwrap();
            let found = usize::from(!open.starts_with('['));
            assert_eq!(v.result_count(), found, "{open}");
            let v = v.at(&next).unwrap();
            assert_eq!(
                (v.mode(), v.result_count()),
                (UpdateMode::Incremental, found)
            );
            let e = shape(deepest + 1).unwrap_err().to_string();
            assert!(
                e.contains("nested more than 128 levels deep"),
                "{open}: {e}"
            );
        }
    };
    small_stack(mib).spawn(test).unwrap().join().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Recursive shapes.

#[test]
fn recursive_shapes_reject_nodes_for_a_reason_that_can_be_shown() {
    let s = shapes(
        "ex:Person a sh:NodeShape ; sh:targetNode ex:a , ex:c , ex:f , ex:h ; sh:property ex:Name , ex:Knows .
         ex:Name sh:path ex:name ; sh:minCount 1 .
         ex:Knows sh:path ex:knows ; sh:minCount 1 ; sh:node ex:Person .",
    );
    // a and b know each other. c leads to e, who has no name, and f to h, who knows nobody.
    let people = "ex:a ex:name 1 ; ex:knows ex:b . ex:b ex:name 1 ; ex:knows ex:a .
        ex:c ex:name 1 ; ex:knows ex:d , ex:a . ex:d ex:name 1 ; ex:knows ex:e , ex:c . ex:e ex:knows ex:a .
        ex:f ex:name 1 ; ex:knows ex:g . ex:g ex:name 1 ; ex:knows ex:h . ex:h ex:name 1 .";
    let mut g = Graph::new_multi(true);
    load(&mut g, people);
    let v = Validator::build_with(&g.commit(""), &s, UpdatePolicy::Dynamic, None).unwrap();
    assert_eq!(
        rows(&v.results()),
        [
            "c <knows> d Node - -",
            "f <knows> g Node - -",
            "h <knows> - MinCount - -"
        ]
    );
    // A name for e is found from c, along the shapes that lead there.
    load(&mut g, &format!("{people} ex:e ex:name 1 ."));
    let v = v.at(&g.commit("")).unwrap();
    assert_eq!(
        rows(&v.results()),
        ["f <knows> g Node - -", "h <knows> - MinCount - -"]
    );
    assert_eq!(
        (v.mode(), v.stats().validated_focus_nodes),
        (UpdateMode::Incremental, 1)
    );
    // A property shape of itself reports every node on the way, once.
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetNode ex:f , ex:c ; sh:property ex:P .
         ex:P sh:path ex:knows ; sh:minCount 1 ; sh:maxCount 1 ; sh:property ex:P , ex:Name .
         ex:Name sh:path ex:name ; sh:minCount 1 .",
    );
    let v = Validator::build(&g.commit(""), &s).unwrap();
    assert_eq!(
        rows(&v.results()),
        [
            "c <knows> - MaxCount - -",
            "d <knows> - MaxCount - -",
            "h <knows> - MinCount - -"
        ]
    );
}

#[test]
fn long_ways_through_recursive_shapes_need_no_stack() {
    let mut g = Graph::new_multi(true);
    let n = 50_000;
    let chain: String = (0..n)
        .map(|i| format!("ex:n{i} ex:next ex:n{} . ", i + 1))
        .collect();
    load(&mut g, &chain);
    let data = g.commit("");
    for (ttl, results) in [
        (
            "ex:S sh:targetNode ex:n0 ; sh:property [ sh:path ex:next ; sh:node ex:S ] .",
            0,
        ),
        // The last node has no next one: n0 fails because of all that follow.
        (
            "ex:S sh:targetNode ex:n0 ; sh:property [ sh:path ex:next ; sh:minCount 1 ; sh:node ex:S ] .",
            1,
        ),
        (
            "ex:S sh:targetNode ex:n0 ; sh:path ex:next ; sh:minCount 1 ; sh:property ex:S .",
            1,
        ),
        (
            "ex:S sh:targetNode ex:n0 ; sh:not ex:T . ex:T sh:path ex:next ; sh:property ex:T .",
            1,
        ),
    ] {
        let v = Validator::build(&data, &shapes(ttl)).unwrap();
        assert_eq!(v.result_count(), results, "{ttl}");
    }
}

#[test]
fn a_node_with_many_values_is_not_evaluated_for_each_one_that_fails() {
    // Nobody has an endless way, but the hub finds out only when all of its values have. They fail one
    // after the other, from the end of the way: the first or the last ones that the hub reads.
    let s = shapes(
        "ex:S sh:targetNode ex:start ; sh:property [ sh:path ex:next ;
           sh:qualifiedMinCount 1 ; sh:qualifiedValueShape ex:S ] .",
    );
    let work = |n: usize, ascending: bool| {
        let mut g = Graph::new_multi(true);
        let node = |i: usize| format!("ex:n{:05}", if ascending { i } else { n - i });
        let ways: String = (0..n)
            .map(|i| {
                format!(
                    "ex:hub ex:next {0} . {0} ex:next {1} . ",
                    node(i),
                    node(i + 1)
                )
            })
            .collect();
        load(
            &mut g,
            &format!(
                "ex:start ex:next ex:hub . {ways} ex:hub ex:next {} .",
                node(n)
            ),
        );
        let v = Validator::build(&g.commit(""), &s).unwrap();
        assert_eq!(v.result_count(), 1);
        v.stats().work
    };
    for ascending in [true, false] {
        let (small, large) = (work(1000, ascending), work(4000, ascending));
        assert!(
            large < 5 * small,
            "{small} for 1000 values, {large} for 4000"
        );
    }
}

#[test]
fn recursive_property_shapes_report_a_node_once() {
    const NODES: usize = 8;
    let mut rng = Rng(0x0DD5_EED6);
    let (mut found, mut most) = (0, 0);
    for case in 0..60 {
        // Property shapes in a ring with further references, so that all are on one cycle.
        let n = 1 + rng.below(4);
        let made: Vec<(char, usize, usize, BTreeSet<usize>)> = (0..n)
            .map(|i| {
                let mut next = BTreeSet::from([(i + 1) % n]);
                next.extend((0..rng.below(3)).map(|_| rng.below(n)));
                (
                    ['p', 'q'][rng.below(2)],
                    rng.below(2),
                    1 + rng.below(2),
                    next,
                )
            })
            .collect();
        let mut ttl = String::new();
        for (i, (p, min, max, next)) in made.iter().enumerate() {
            ttl.push_str(&format!(
                "ex:P{i} sh:path ex:{p} ; sh:minCount {min} ; sh:maxCount {max} . "
            ));
            for j in next {
                ttl.push_str(&format!("ex:P{i} sh:property ex:P{j} . "));
            }
        }
        // Two shapes lead to the ring: a node shape, and the first of the ring itself.
        let last = n - 1;
        ttl.push_str(&format!(
            "ex:S a sh:NodeShape ; sh:targetClass ex:C ; sh:property ex:P{last} . "
        ));
        ttl.push_str("ex:P0 sh:targetClass ex:C .");
        let s = shapes(&ttl);
        let mut edges: BTreeSet<(usize, char, usize)> = BTreeSet::new();
        let mut g = Graph::new_multi(true);
        let mut v = Validator::build_with(&g.commit(""), &s, UpdatePolicy::Dynamic, None).unwrap();
        for step in 0..5 {
            for _ in 0..if step == 0 { 14 } else { 2 } {
                let edge = (rng.below(NODES), ['p', 'q'][rng.below(2)], rng.below(NODES));
                if !edges.remove(&edge) {
                    edges.insert(edge);
                }
            }
            let mut data = String::from("ex:n0 a ex:C . ex:n1 a ex:C . ");
            for (x, p, y) in &edges {
                data.push_str(&format!("ex:n{x} ex:{p} ex:n{y} . "));
            }
            load(&mut g, &data);
            v = v.at(&g.commit("")).unwrap();
            let mut expected = Vec::new();
            for (start, focus) in [(last, 0), (last, 1), (0, 0), (0, 1)] {
                let mut seen = BTreeSet::from([(start, focus)]);
                let mut queue = vec![(start, focus)];
                while let Some((i, x)) = queue.pop() {
                    let (p, min, max, next) = &made[i];
                    let of = edges.iter().filter(|(s, q, _)| (*s, q) == (x, p));
                    let values: Vec<usize> = of.map(|(_, _, o)| *o).collect();
                    if values.len() < *min {
                        expected.push(format!("P{i} n{x} MinCount"));
                    }
                    if values.len() > *max {
                        expected.push(format!("P{i} n{x} MaxCount"));
                    }
                    for (&j, &y) in next.iter().flat_map(|j| values.iter().map(move |y| (j, y))) {
                        if seen.insert((j, y)) {
                            queue.push((j, y));
                        }
                    }
                }
            }
            let mut results: Vec<String> = (v.results().iter())
                .map(|r| {
                    let of = [r.source_shape(), r.focus_node(), r.constraint_component()].join(" ");
                    let of = of.replace(EX, "").replace(SH, "");
                    of.replace("ConstraintComponent", "")
                })
                .collect();
            expected.sort();
            results.sort();
            assert_eq!(results, expected, "case {case}, step {step}: {ttl}\n{data}");
            check_equal_to_fresh(&v, &format!("case {case}, step {step}"));
            found += results.len();
            most = most.max(results.len());
        }
    }
    assert!(found > 1000 && most > 15, "{found}, {most}");
}

#[test]
fn results_for_a_node_are_those_that_name_it() {
    // A property shape is reported for the values it validates, also below another root (`ex:S`), for
    // several of them, and for the nodes that it leads to itself.
    let s = shapes(
        "ex:S sh:targetNode ex:a ; sh:path ex:p ; sh:property ex:P .
         ex:T a sh:NodeShape ; sh:targetNode ex:a , ex:b ; sh:property ex:P ; sh:nodeKind sh:Literal .
         ex:P sh:path ex:q ; sh:minCount 1 ; sh:property ex:P .",
    );
    let check = |v: &Validator| {
        let all = v.results();
        for local in ["a", "b", "c", "d", "none"] {
            let node = ex(local);
            let named = all.iter().filter(|r| r.focus_node() == node);
            assert_eq!(
                v.results_for(&node),
                named.cloned().collect::<Vec<_>>(),
                "{node}"
            );
        }
    };
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:a ex:p ex:b ; ex:q ex:c .");
    let v1 = Validator::build_with(&g.commit("v1"), &s, UpdatePolicy::Dynamic, None).unwrap();
    check(&v1);
    // `ex:b` below both roots, as the value of `ex:a` and for itself, and as no literal.
    assert_eq!(v1.results_for(&ex("b")).len(), 3);
    assert_eq!(v1.results_for(&ex("c")).len(), 1);
    load(&mut g, "ex:a ex:p ex:b ; ex:q ex:c . ex:b ex:q ex:d .");
    let v2 = v1.at(&g.commit("v2")).unwrap();
    assert_eq!(v2.mode(), UpdateMode::Incremental);
    check(&v2);
    assert_eq!(v2.results_for(&ex("b")).len(), 1);
    assert_eq!(v2.results_for(&ex("d")).len(), 2);
}

/// A constraint of the shapes that [`recursive_shapes_have_their_greatest_solution`] makes; numbers
/// are shapes, letters predicates.
#[derive(Clone, Copy, Debug)]
enum Part {
    /// A property shape with a count.
    Min(char, usize),
    /// A query: some value.
    Query(char),
    /// A property shape with `sh:node`: every value conforms.
    All(char, usize),
    /// A property shape with `sh:qualifiedMinCount 1`: some value conforms.
    Some(char, usize),
    Node(usize),
    Or(usize, usize),
    And(usize, usize),
    Not(usize),
}

/// Shapes by their definition: `conforms[shape][node]` is the largest solution, found by assuming all
/// of it and striking out what is wrong until nothing is. Shapes below `lower` do not refer to others
/// above, so theirs come first.
fn greatest_solution(
    shapes: &[Vec<Part>],
    lower: usize,
    edges: &BTreeSet<(usize, char, usize)>,
    nodes: usize,
) -> Vec<Vec<bool>> {
    let mut conforms = vec![vec![true; nodes]; shapes.len()];
    let values = |x: usize, p: char| -> Vec<usize> {
        let of = edges.iter().filter(|(s, q, _)| (*s, *q) == (x, p));
        of.map(|(_, _, o)| *o).collect()
    };
    for stratum in [0..lower, lower..shapes.len()] {
        loop {
            let before = conforms.clone();
            for s in stratum.clone() {
                for x in 0..nodes {
                    let holds = |part: &Part| match *part {
                        Part::Min(p, n) => values(x, p).len() >= n,
                        Part::Query(p) => !values(x, p).is_empty(),
                        Part::All(p, t) => values(x, p).iter().all(|&y| before[t][y]),
                        Part::Some(p, t) => values(x, p).iter().any(|&y| before[t][y]),
                        Part::Node(t) => before[t][x],
                        Part::Or(t, u) => before[t][x] || before[u][x],
                        Part::And(t, u) => before[t][x] && before[u][x],
                        Part::Not(t) => !before[t][x],
                    };
                    conforms[s][x] = shapes[s].iter().all(holds);
                }
            }
            if conforms == before {
                break;
            }
        }
    }
    conforms
}

#[test]
fn recursive_shapes_have_their_greatest_solution() {
    const NODES: usize = 7;
    let mut rng = Rng(0x0DD5_EED5);
    let (mut failed, mut incremental, mut recursive) = (0, 0, 0);
    for case in 0..150 {
        // Two shapes that refer to each other, and three that refer to all of them.
        let (lower, all) = (2, 5);
        let mut made: Vec<Vec<Part>> = Vec::new();
        for s in 0..all {
            let below = if s < lower { lower } else { all };
            let mut parts = Vec::new();
            for _ in 0..1 + rng.below(3) {
                let p = ['p', 'q'][rng.below(2)];
                let (t, u) = (rng.below(below), rng.below(below));
                parts.push(match rng.below(9) {
                    0 | 1 => Part::Min(p, 1 + rng.below(2)),
                    8 => Part::Query(p),
                    2 | 3 => Part::All(p, t),
                    4 => Part::Some(p, t),
                    5 => Part::Node(t),
                    6 if s >= lower => Part::Not(rng.below(lower)),
                    6 => Part::And(t, u),
                    _ => Part::Or(t, u),
                });
            }
            made.push(parts);
        }
        let mut ttl = String::new();
        for (s, parts) in made.iter().enumerate() {
            ttl.push_str(&format!(
                "ex:S{s} a sh:NodeShape . ex:Check{s} sh:node ex:S{s} . "
            ));
            for x in 0..NODES {
                ttl.push_str(&format!("ex:Check{s} sh:targetNode ex:n{x} . "));
            }
            for part in parts {
                let constraint = match part {
                    Part::Min(p, n) => format!("sh:property [ sh:path ex:{p} ; sh:minCount {n} ]"),
                    Part::Query(p) => format!(
                        "sh:sparql [ sh:select \"SELECT $this {{ FILTER NOT EXISTS {{ $this <{EX}{p}> ?o }} }}\" ]"
                    ),
                    Part::All(p, t) => format!("sh:property [ sh:path ex:{p} ; sh:node ex:S{t} ]"),
                    Part::Some(p, t) => format!(
                        "sh:property [ sh:path ex:{p} ; sh:qualifiedMinCount 1 ; sh:qualifiedValueShape ex:S{t} ]"
                    ),
                    Part::Node(t) => format!("sh:node ex:S{t}"),
                    Part::Or(t, u) => format!("sh:or ( ex:S{t} ex:S{u} )"),
                    Part::And(t, u) => format!("sh:and ( ex:S{t} ex:S{u} )"),
                    Part::Not(t) => format!("sh:not ex:S{t}"),
                };
                ttl.push_str(&format!("ex:S{s} {constraint} . "));
            }
        }
        let s = shapes(&ttl);
        recursive += usize::from(ttl.contains("sh:node ex:S"));
        let mut edges: BTreeSet<(usize, char, usize)> = BTreeSet::new();
        let mut g = Graph::new_multi(true);
        let mut v = Validator::build_with(&g.commit(""), &s, UpdatePolicy::Dynamic, None).unwrap();
        for step in 0..6 {
            for _ in 0..if step == 0 { 12 } else { 1 + rng.below(3) } {
                let edge = (rng.below(NODES), ['p', 'q'][rng.below(2)], rng.below(NODES));
                if !edges.remove(&edge) {
                    edges.insert(edge);
                }
            }
            let data: String = edges
                .iter()
                .map(|(x, p, y)| format!("ex:n{x} ex:{p} ex:n{y} . "))
                .collect();
            load(&mut g, &data);
            v = v.at(&g.commit("")).unwrap();
            incremental += usize::from(v.mode() == UpdateMode::Incremental);
            let conforms = greatest_solution(&made, lower, &edges, NODES);
            let found: BTreeSet<(String, String)> = (v.results().iter())
                .map(|r| {
                    (
                        r.source_shape().replace(EX, ""),
                        r.focus_node().replace(EX, ""),
                    )
                })
                .collect();
            let expected: BTreeSet<(String, String)> = (0..all)
                .flat_map(|s| (0..NODES).map(move |x| (s, x)))
                .filter(|&(s, x)| !conforms[s][x])
                .map(|(s, x)| (format!("Check{s}"), format!("n{x}")))
                .collect();
            failed += expected.len();
            assert_eq!(
                found, expected,
                "case {case}, step {step}: {made:?}\n{data}"
            );
            check_equal_to_fresh(&v, &format!("case {case}, step {step}"));
        }
    }
    assert!(
        failed > 5000 && incremental > 500 && recursive > 100,
        "{failed}, {incremental}, {recursive}"
    );
}

// ---------------------------------------------------------------------------------------------
// Failures in nested shapes.

/// A constraint of a shape that is made at random, with the constraints of the shapes in it.
#[derive(Clone, Debug)]
enum Check {
    /// A value of this predicate.
    Has(char),
    /// The same, checked by a query.
    Query(char),
    /// A query that signals a failure for nodes with `ex:f` and has no result.
    Fails,
    Not(Vec<Check>),
    Node(Vec<Check>),
    And([Vec<Check>; 2]),
    Or([Vec<Check>; 2]),
    Xone([Vec<Check>; 2]),
    /// Every value of this predicate conforms.
    All(char, Vec<Check>),
    /// Some value conforms and, with the flag, to none of the sibling shapes.
    Some(char, Vec<Check>, bool),
}

fn random_checks(rng: &mut Rng, depth: usize, queries: bool) -> Vec<Check> {
    let one = |rng: &mut Rng| {
        let p = ['p', 'q'][rng.below(2)];
        let kind = if depth == 0 { 0 } else { rng.below(11) };
        let inner = |rng: &mut Rng| random_checks(rng, depth - 1, queries);
        match kind {
            0..=3 => match if queries { rng.below(6) } else { 0 } {
                0 | 1 => Check::Has(p),
                2..=4 => Check::Query(p),
                _ => Check::Fails,
            },
            4 | 5 => Check::Not(inner(rng)),
            6 => Check::Node(inner(rng)),
            7 => Check::And([inner(rng), inner(rng)]),
            8 => Check::Or([inner(rng), inner(rng)]),
            9 => Check::Xone([inner(rng), inner(rng)]),
            _ => Check::All(p, inner(rng)),
        }
    };
    let mut checks: Vec<Check> = (0..1 + rng.below(3)).map(|_| one(rng)).collect();
    if depth > 0 && rng.below(6) == 0 {
        // Siblings, for one property and for both.
        checks.extend(['p', 'q', 'p'].map(|p| {
            let inner = random_checks(rng, depth - 1, queries);
            Check::Some(p, inner, rng.below(3) > 0)
        }));
    }
    checks
}

/// Whether the node `x` conforms to a shape with these constraints, and whether checking everything
/// that the shape leads to signals a failure.
fn check_all(checks: &[Check], x: usize, data: &BTreeSet<(usize, char, usize)>) -> (bool, bool) {
    let values = |p: char| {
        let of_x = data.iter().filter(move |(s, q, _)| (*s, *q) == (x, p));
        of_x.map(|(_, _, o)| *o)
    };
    let failed = Cell::new(false);
    let conforms = |checks: &[Check], x: usize| {
        let (conforms, fails) = check_all(checks, x, data);
        failed.set(failed.get() || fails);
        conforms
    };
    let mut all = true;
    for (i, check) in checks.iter().enumerate() {
        all &= match check {
            Check::Has(p) | Check::Query(p) => values(*p).next().is_some(),
            Check::Fails => {
                failed.set(failed.get() || values('f').next().is_some());
                continue;
            }
            Check::Not(inner) => !conforms(inner, x),
            Check::Node(inner) => conforms(inner, x),
            Check::And(two) => two.each_ref().map(|c| conforms(c, x)) == [true, true],
            Check::Or(two) => two.each_ref().map(|c| conforms(c, x)) != [false, false],
            Check::Xone([a, b]) => conforms(a, x) != conforms(b, x),
            Check::All(p, inner) => values(*p).filter(|&y| !conforms(inner, y)).count() == 0,
            Check::Some(p, inner, disjoint) => {
                let siblings = checks
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != i && *disjoint);
                let siblings: Vec<&Vec<Check>> = siblings
                    .filter_map(|(_, c)| match c {
                        Check::Some(_, inner, _) => Some(inner),
                        _ => None,
                    })
                    .collect();
                let counts = |y: &usize| {
                    let others = siblings.iter().filter(|s| conforms(s, *y)).count();
                    conforms(inner, *y) && others == 0
                };
                values(*p).filter(counts).count() > 0
            }
        };
    }
    (all, failed.get())
}

/// Writes a shape with these constraints. Its shapes and queries are blank nodes with labels in a
/// random order. Returns the one of the shape.
fn write_checks(checks: &[Check], rng: &mut Rng, out: &mut String) -> String {
    let new = |rng: &mut Rng, out: &String| format!("_:l{}x{}", rng.below(1 << 20), out.len());
    let label = new(rng, out);
    for check in checks {
        let own = new(rng, out);
        // What `own` is, if it is something, and the constraint.
        let (is, constraint) = match check {
            Check::Has(p) => (format!("sh:path ex:{p} ; sh:minCount 1"), "sh:property"),
            Check::Query(p) => (
                format!(
                    "sh:select \"SELECT $this {{ FILTER NOT EXISTS {{ $this <{EX}{p}> ?o }} }}\""
                ),
                "sh:sparql",
            ),
            Check::Fails => (
                format!("sh:select \"SELECT $this (true AS ?failure) {{ $this <{EX}f> ?o }}\""),
                "sh:sparql",
            ),
            Check::Not(inner) | Check::Node(inner) => {
                let inner = write_checks(inner, rng, out);
                let p = if matches!(check, Check::Not(_)) {
                    "not"
                } else {
                    "node"
                };
                out.push_str(&format!("{label} sh:{p} {inner} . "));
                continue;
            }
            Check::And(two) | Check::Or(two) | Check::Xone(two) => {
                let [a, b] = two.each_ref().map(|inner| write_checks(inner, rng, out));
                let p = match check {
                    Check::And(_) => "and",
                    Check::Or(_) => "or",
                    _ => "xone",
                };
                out.push_str(&format!("{label} sh:{p} ( {a} {b} ) . "));
                continue;
            }
            Check::All(p, inner) => {
                let inner = write_checks(inner, rng, out);
                (format!("sh:path ex:{p} ; sh:node {inner}"), "sh:property")
            }
            Check::Some(p, inner, disjoint) => {
                let inner = write_checks(inner, rng, out);
                let is = format!(
                    "sh:path ex:{p} ; sh:qualifiedMinCount 1 ; sh:qualifiedValueShape {inner} ;
                       sh:qualifiedValueShapesDisjoint {disjoint}"
                );
                (is, "sh:property")
            }
        };
        out.push_str(&format!("{own} {is} . {label} {constraint} {own} . "));
    }
    label
}

/// Follows random shapes, each with two sets of names for its blank nodes, through random versions of
/// five nodes. Calls `check` with the shape, the data and what the validations of the version say.
fn follow_checks(
    seed: u64,
    predicates: &[char],
    objects: &[String],
    mut check: impl FnMut(&[Check], &BTreeSet<(usize, char, usize)>, [Result<Validator, Error>; 4]),
) {
    let mut rng = Rng(seed);
    for _ in 0..200 / ONE_IN {
        let queries = predicates.contains(&'f');
        let checks = random_checks(&mut rng, 3, queries);
        let shapes = [0, 1].map(|_| {
            let mut ttl = String::new();
            let label = write_checks(&checks, &mut rng, &mut ttl);
            let nodes = "ex:n0 , ex:n1 , ex:n2 , ex:n3 , ex:n4";
            shapes(&format!(
                "{ttl} ex:S sh:targetNode {nodes} ; sh:node {label} ."
            ))
        });
        let mut data: BTreeSet<(usize, char, usize)> = BTreeSet::new();
        let mut g = Graph::new_multi(true);
        let build = |s: &Snapshot, i: usize| {
            Validator::build_with(s, &shapes[i], UpdatePolicy::Dynamic, None)
        };
        let empty = g.commit("");
        let mut last = [0, 1].map(|i| build(&empty, i).unwrap());
        for _ in 0..8 {
            for _ in 0..1 + rng.below(3) {
                let p = predicates[rng.below(predicates.len())];
                let edge = (rng.below(5), p, rng.below(objects.len()));
                if !data.remove(&edge) {
                    data.insert(edge);
                }
                toggle(
                    &mut g,
                    [
                        &ex(&format!("n{}", edge.0)),
                        &objects[edge.2],
                        &ex(&p.to_string()),
                    ],
                );
            }
            let now = g.commit("");
            let moved = [0, 1].map(|i| last[i].at(&now));
            for (last, moved) in last.iter_mut().zip(&moved) {
                if let Ok(moved) = moved {
                    *last = moved.clone();
                }
            }
            let [a, b] = moved;
            check(&checks, &data, [a, b, build(&now, 0), build(&now, 1)]);
        }
    }
}

#[test]
fn a_failure_is_an_error_wherever_a_shape_leads_to_it() {
    let nodes: Vec<String> = (0..5).map(|i| ex(&format!("n{i}"))).collect();
    let mut counts = [0; 3];
    let predicates = ['p', 'q', 'p', 'q', 'p', 'q', 'f'];
    follow_checks(0x0556, &predicates, &nodes, |checks, data, found| {
        let expected: Vec<(bool, bool)> = (0..5).map(|x| check_all(checks, x, data)).collect();
        let failed = expected.iter().any(|(_, failed)| *failed);
        for v in found {
            match v {
                Ok(v) => {
                    let conforms = nodes.iter().map(|n| (v.results_for(n).is_empty(), false));
                    assert_eq!(
                        conforms.collect::<Vec<_>>(),
                        expected,
                        "{checks:?}\n{data:?}"
                    );
                    counts[usize::from(v.mode() == UpdateMode::Incremental)] += 1;
                }
                Err(e) => {
                    let why = e.to_string();
                    assert!(why.contains("true as its ?failure"), "{why}");
                    assert!(failed, "{checks:?}\n{data:?}");
                    counts[2] += 1;
                }
            }
        }
    });
    assert!(counts.iter().all(|n| *n > 500 / ONE_IN), "{counts:?}");
}

#[test]
fn a_nested_check_that_has_failed_goes_on_to_the_queries() {
    // Constraints for ex:a and its next node ex:b that do not hold, before and after the query in the
    // order of their names.
    let inner = [
        "sh:nodeKind sh:Literal",
        "sh:sparql _:a . _:a sh:select \"SELECT $this {}\"",
        "sh:sparql _:z . _:z sh:select \"SELECT $this {}\"",
        "sh:property _:a . _:a sh:path ex:none ; sh:minCount 1",
        "sh:property _:z . _:z sh:path ex:none ; sh:minCount 1",
    ];
    let outer = [
        "ex:S sh:not ex:Inner .",
        "ex:S sh:not [ sh:node ex:Inner ] .",
        "ex:S sh:or ( [ sh:nodeKind sh:IRI ] ex:Inner ) .",
        "ex:S sh:xone ( ex:Inner [ sh:nodeKind sh:IRI ] ) .",
        "ex:S sh:not [ sh:and ( ex:Inner ex:Inner ) ] .",
        "ex:S sh:not [ sh:property [ sh:path [ sh:zeroOrOnePath ex:next ] ; sh:node ex:Inner ] ] .",
        "ex:S sh:property [ sh:path ex:next ; sh:qualifiedMaxCount 0 ; sh:qualifiedValueShape ex:Inner ] .",
        // A sibling shape, for a value that nothing else checks against it and that does not count.
        "ex:S sh:property ex:One , ex:Two .
         ex:One sh:path ex:next ; sh:qualifiedMinCount 0 ; sh:qualifiedValueShapesDisjoint true ;
           sh:qualifiedValueShape [ sh:nodeKind sh:Literal ] .
         ex:Two sh:path ex:none ; sh:qualifiedMinCount 0 ; sh:qualifiedValueShape ex:Inner .",
        // On a cycle, where ex:Round fails before ex:Inner is found.
        "ex:S sh:not ex:Round . ex:Round sh:nodeKind sh:Literal ; sh:property [ sh:path ex:next ;
           sh:node ex:Back ] . ex:Back sh:node ex:Inner ; sh:property [ sh:path ex:next ; sh:node ex:Round ] .",
    ];
    for (outer, inner) in outer.iter().flat_map(|o| inner.iter().map(move |i| (o, i))) {
        let shapes = shapes(&format!(
            "ex:S sh:targetNode ex:a . {outer} ex:Inner {inner} . ex:Inner sh:sparql _:m .
             _:m sh:select \"SELECT $this ?failure {{ $this <{EX}bad> ?failure }}\" ."
        ));
        let mut g = Graph::new_multi(true);
        load(&mut g, "ex:a ex:next ex:b . ex:b ex:next ex:a .");
        let v = Validator::build_with(&g.commit(""), &shapes, UpdatePolicy::Dynamic, None).unwrap();
        assert!(v.conforms(), "{outer} {inner}");
        load(
            &mut g,
            "ex:a ex:next ex:b . ex:b ex:next ex:a . ex:a ex:bad false . ex:b ex:bad false .",
        );
        let next = v.at(&g.commit("")).unwrap();
        assert_eq!(
            (next.mode(), next.conforms()),
            (UpdateMode::Incremental, true)
        );
        load(
            &mut g,
            "ex:a ex:next ex:b . ex:b ex:next ex:a . ex:a ex:bad true . ex:b ex:bad true .",
        );
        let bad = g.commit("");
        for failed in [next.at(&bad), Validator::build(&bad, &shapes)] {
            let why = failed.unwrap_err().to_string();
            assert!(
                why.contains("true as its ?failure"),
                "{outer} {inner}: {why}"
            );
        }
    }
}

#[test]
fn the_names_of_blank_nodes_in_shapes_decide_about_nothing() {
    // The last two objects are no terms, so edges to them are an error where a check reads them.
    let mut objects: Vec<String> = (0..5).map(|i| ex(&format!("n{i}"))).collect();
    objects.extend(["bad id".into(), "\"1".into()]);
    let mut counts = [0; 2];
    follow_checks(0x0557, &['p', 'q'], &objects, |checks, data, found| {
        let found = found.map(|v| v.map(|v| (summary(&v), v.stats().work, v.mode())));
        let [a, b, fresh_a, fresh_b] = found;
        assert_eq!(a, b, "{checks:?}\n{data:?}");
        assert_eq!(fresh_a, fresh_b, "{checks:?}\n{data:?}");
        let rows = |found: Result<(_, _, _), Error>| found.map(|(rows, _, _)| rows);
        counts[usize::from(a.is_ok())] += 1;
        assert_eq!(rows(a), rows(fresh_a), "{checks:?}\n{data:?}");
    });
    assert!(counts.iter().all(|n| *n > 240 / ONE_IN), "{counts:?}");
}

// ---------------------------------------------------------------------------------------------
// The blank nodes of the shapes graph and those of the data.

/// Toggles the triples of a document. Its blank nodes keep the labels that they have there.
fn toggle_all(g: &mut Graph, trig: &str) {
    let dataset = rdf::parse_dataset(&format!("{PREFIXES}{trig}"), Format::TriG, None).unwrap();
    for q in dataset.quads() {
        let graph = q.graph().map(|g| format!(" {}", g.to_node_id()));
        let key = format!("{}{}", q.predicate().as_str(), graph.unwrap_or_default());
        let [s, o] = [q.subject(), q.object()].map(|t| t.to_node_id());
        toggle(g, [&s, &o, &key]);
    }
}

fn labelled(trig: &str) -> Snapshot {
    let mut g = Graph::new_multi(true);
    toggle_all(&mut g, trig);
    g.commit("")
}

/// A constraint component for each kind of query whose parameter is compared with the data.
const COMPARE: &str = r#"
    ex:Is a sh:ConstraintComponent ; sh:parameter ex:IsParameter ; sh:validator ex:AskIs .
    ex:IsParameter sh:path ex:is . ex:AskIs a sh:SPARQLAskValidator ; sh:ask "ASK { FILTER(?value = ?is) }" .
    ex:Has a sh:ConstraintComponent ; sh:parameter ex:HasParameter ; sh:propertyValidator ex:SelectHas .
    ex:HasParameter sh:path ex:has . ex:SelectHas a sh:SPARQLSelectValidator ;
        sh:message "no {$has}" ;
        sh:select "SELECT $this ($has AS ?value) { FILTER NOT EXISTS { $this $PATH $has } }" .
    ex:Says a sh:ConstraintComponent ; sh:parameter ex:SaysParameter ; sh:validator ex:AskSays .
    ex:SaysParameter sh:path ex:says . ex:AskSays a sh:SPARQLAskValidator ;
        sh:ask "PREFIX ex: <http://example.org/> ASK { $this ex:p <<( ex:c ex:q <<( $says ex:q ex:b )>> )>> }" .
"#;

#[test]
fn a_blank_node_of_the_shapes_graph_is_one_of_the_data_only_if_they_share_it() {
    const TERM: &str = "<<( ex:c ex:q <<( _:n ex:q ex:b )>> )>>";
    // A value of `ex:p`, a constraint for it, and the results where `_:n` is one node and where it
    // is two.
    let cases: [(&str, &str, &[&str], &[&str]); 11] = [
        ("_:n", "sh:hasValue _:n", &[], &["a <p> - HasValue - -"]),
        ("_:n", "sh:in ( ex:c _:n )", &[], &["a <p> _:n In - -"]),
        (
            "_:n",
            "sh:not [ sh:in ( _:n ) ]",
            &["a <p> _:n Not - -"],
            &[],
        ),
        (TERM, "sh:hasValue TERM", &[], &["a <p> - HasValue - -"]),
        ("_:n", "ex:is _:n", &[], &["a <p> _:n Is - -"]),
        ("_:n", "ex:has _:n", &[], &["a <p> _:n Has - \"no _:n\""]),
        // Another value, whatever the blank node is.
        (
            "ex:c",
            "sh:hasValue _:n",
            &["a <p> - HasValue - -"],
            &["a <p> - HasValue - -"],
        ),
        (
            "ex:c",
            "sh:hasValue ex:c ; sh:in ( _:n ex:c ) ; ex:is ex:c ; ex:has ex:c",
            &[],
            &[],
        ),
        // Inside a term, where no node of the graph shows its label.
        (
            TERM,
            "ex:says _:n",
            &[],
            &["a <p> <<( <c> <q> <<( _:n <q> <b> )>> )>> Says - -"],
        ),
        // The last label of all: no name that `_:n` gets in queries can be one of the data.
        (
            "_:\u{effff}n",
            "ex:is _:n",
            &["a <p> _:\u{effff}n Is - -"],
            &["a <p> _:\u{effff}n Is - -"],
        ),
        (
            "<<( ex:c ex:q <<( _:\u{effff}n ex:q ex:b )>> )>>",
            "ex:says _:n",
            &["a <p> <<( <c> <q> <<( _:\u{effff}n <q> <b> )>> )>> Says - -"],
            &["a <p> <<( <c> <q> <<( _:\u{effff}n <q> <b> )>> )>> Says - -"],
        ),
    ];
    for (value, constraint, shared, apart) in cases {
        let check = |data: &Snapshot, shapes: Shapes, expected: &[&str], what: &str| {
            let v = Validator::build(data, &shapes).unwrap();
            let rows: Vec<String> = rows(&v.results());
            let rows: Vec<String> = rows.iter().map(|r| r.replace("_:other", "_:n")).collect();
            assert_eq!(rows, expected, "{constraint}: {what}");
        };
        let data = format!("ex:a ex:p {value} .");
        let shape = |label: &str| {
            let constraint = constraint.replace("TERM", TERM).replace("_:n", label);
            format!("{COMPARE} ex:S sh:targetNode ex:a ; sh:path ex:p ; {constraint} .")
        };
        // A document or a snapshot of its own, with the same label or another one.
        for label in ["_:n", "_:other"] {
            let (data, document) = (labelled(&data), shape(label));
            check(&data, shapes(&document), apart, "a document");
            let snapshot = Shapes::from_snapshot(&labelled(&document)).unwrap();
            check(&data, snapshot, apart, "a snapshot");
        }

        let in_graph = format!("ex:shapes {{ {} }}", shape("_:n"));
        let of = |s: &Snapshot| {
            Shapes::from_snapshot_graphs(s, &Graphs::named(&ex("shapes")).unwrap()).unwrap()
        };
        let change = |s: &Snapshot, trig: &str| {
            let mut g = s.branch();
            toggle_all(&mut g, trig);
            g.commit("")
        };
        // Graphs of one dataset, also of two of its versions.
        let one = labelled(&format!("{data} {in_graph}"));
        let [later, other] = ["ex:a ex:q ex:b .", "ex:a ex:q ex:c ."].map(|t| change(&one, t));
        check(&one, of(&one), shared, "one dataset");
        check(&later, of(&one), shared, "a later version");
        check(&one, of(&later), shared, "an earlier version");
        check(&other, of(&later), shared, "two branches");
        // Two versions that have got the node on their own.
        let root = labelled("ex:x ex:y ex:z .");
        check(
            &change(&root, &data),
            of(&change(&root, &in_graph)),
            apart,
            "two new nodes",
        );
    }
}

/// A label that the data has only inside a triple term is one of its labels all the same, and a node of
/// its own changes no triple.
#[test]
fn a_node_without_triples_does_not_change_which_blank_nodes_are_of_the_data() {
    let label = "_:\u{effff}n";
    let shapes = shapes(&format!(
        "{COMPARE} ex:S sh:targetNode ex:a ; sh:path ex:p ; ex:says _:n ; ex:has _:n ."
    ));
    let mut g = Graph::new_multi(true);
    toggle_all(
        &mut g,
        &format!("ex:a ex:p <<( ex:c ex:q <<( {label} ex:q ex:b )>> )>> ."),
    );
    let first = g.commit("");
    g.add_node(label).unwrap();
    let last = g.commit("");
    for policy in [UpdatePolicy::Dynamic, UpdatePolicy::Conservative] {
        let v = Validator::build_with(&first, &shapes, policy, None).unwrap();
        assert_eq!(v.result_count(), 2);
        let next = v.at(&last).unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        check_equal_to_fresh(&next, "a node without triples");
    }
}

#[test]
fn changes_are_between_validations_against_the_same_blank_nodes() {
    let shape = "ex:S sh:targetNode ex:a ; sh:path ex:p ; sh:hasValue _:n .";
    let data = labelled(&format!("ex:a ex:p _:n . ex:shapes {{ {shape} }}"));
    let graph = Graphs::named(&ex("shapes")).unwrap();
    let of_data = || Shapes::from_snapshot_graphs(&data, &graph).unwrap();
    let [a, b, c, d] = [of_data(), of_data(), shapes(shape), shapes(shape)]
        .map(|shapes| Validator::build(&data, &shapes).unwrap());
    assert_eq!([a.result_count(), c.result_count()], [0, 1]);
    assert_eq!(check_changes(&a, &b, "one node"), (0, 0));
    assert_eq!(check_changes(&c, &d, "two nodes"), (0, 0));
    assert!(matches!(a.changes(&c), Err(Error::IndexMismatch(_))));
}

#[test]
fn reports_keep_the_blank_nodes_of_the_shapes_graph_and_of_the_data_apart() {
    // A shape is the parameter of its own component, whose query returns it, alone and in a term.
    let shape = |label: &str| {
        format!(
            "{COMPARE} {label} sh:targetSubjectsOf ex:p ; sh:path ex:p ; ex:has {label} ;
               ex:both {label} ; sh:sparql [ sh:select \"SELECT $this {{}}\" ] .
             ex:Both a sh:ConstraintComponent ; sh:parameter ex:BothParameter ; sh:propertyValidator ex:SelectBoth .
             ex:BothParameter sh:path ex:both . ex:SelectBoth a sh:SPARQLSelectValidator ;
               sh:select \"SELECT $this (TRIPLE($this, <urn:q>, $both) AS ?value) {{}}\" ."
        )
    };
    let objects = |v: &Validator, p: &str| -> BTreeSet<String> {
        let report = v.report().to_dataset().unwrap();
        let quads = report.quads().iter();
        let quads = quads.filter(|q| q.predicate().as_str() == sh(p));
        quads.map(|q| q.object().to_node_id()).collect()
    };
    let check = |focus: &str, data: &Snapshot, shapes: Shapes, one: bool| {
        let v = Validator::build(data, &shapes).unwrap();
        assert_eq!(v.result_count(), 3);
        let [node, shape] = ["focusNode", "sourceShape"].map(|p| {
            let found = objects(&v, p);
            assert_eq!(found.len(), 1, "{found:?}");
            found.into_iter().next().unwrap()
        });
        assert_eq!(node, focus);
        assert_eq!(node == shape, one, "{shape}");
        let term = format!("<<( {node} <urn:q> {shape} )>>");
        assert_eq!(objects(&v, "value"), BTreeSet::from([shape, term]));
        // The results name the shape and the parameter as the shapes graph does.
        let results = v.results();
        let name = results[0].source_shape();
        let values: Vec<&str> = results.iter().filter_map(|r| r.value()).collect();
        assert_eq!(values.len(), 2);
        assert!(
            values.contains(&name) && values.contains(&&*format!("<<( {focus} <urn:q> {name} )>>"))
        );
        // As a graph of its own the report has stable labels.
        v.report().to_snapshot("").unwrap();
    };
    for focus in ["_:n", "_:\u{effff}n"] {
        let data = labelled(&format!("{focus} ex:p _:nx1 ."));
        for label in ["_:n", "_:other", "_:nx1"] {
            let shape = shape(label);
            check(focus, &data, shapes(&shape), false);
            let snapshot = Shapes::from_snapshot(&labelled(&shape)).unwrap();
            check(focus, &data, snapshot, false);
        }
    }
    let one = labelled(&format!(
        "_:n ex:p _:nx1 . ex:shapes {{ {} }}",
        shape("_:n")
    ));
    let graph = Graphs::named(&ex("shapes")).unwrap();
    check(
        "_:n",
        &one,
        Shapes::from_snapshot_graphs(&one, &graph).unwrap(),
        true,
    );
}

/// The labels of the blank nodes that a version has anywhere.
fn labels_in(s: &Snapshot) -> BTreeSet<String> {
    let quads = RdfView::new(s).unwrap().quads();
    let graphs = quads.iter().filter_map(|q| q.graph());
    let nodes = s.nodes();
    let text: Vec<&str> = nodes.iter().map(|n| &**n).chain(graphs).collect();
    let words = text.iter().flat_map(|t| t.split(' '));
    words
        .filter(|w| w.starts_with("_:"))
        .map(str::to_string)
        .collect()
}

/// What `shapes` says about the version `data`, to the letter: `shared` has the labels of the blank
/// nodes that are the same in both.
fn compare_values(shapes: &Snapshot, data: &Snapshot, shared: &BTreeSet<String>) -> Vec<String> {
    let of = |s: &Snapshot, graph: Option<&str>, p: &str| -> BTreeSet<(String, String)> {
        let quads = RdfView::new(s).unwrap().quads();
        let quads = quads
            .iter()
            .filter(|q| q.graph() == graph && q.predicate() == p);
        quads
            .map(|q| (q.subject().to_string(), q.object().to_string()))
            .collect()
    };
    let graph = ex("shapes");
    let objects = |p: &str| of(shapes, Some(&graph), p).into_iter().map(|(_, o)| o);
    let own = |t: &str| {
        t.split(' ')
            .any(|w| w.starts_with("_:") && !shared.contains(w))
    };
    let same = |t: &str, v: &str| t == v && !own(t);
    let triples = of(data, None, &ex("p"));
    let subjects: BTreeSet<&String> = triples.iter().map(|(s, _)| s).collect();
    let mut rows = Vec::new();
    for s in subjects {
        let values: Vec<&String> = triples
            .iter()
            .filter(|(x, _)| x == s)
            .map(|(_, v)| v)
            .collect();
        let is = |t: &str| values.iter().any(|v| same(t, v));
        rows.extend(
            objects(&sh("hasValue"))
                .filter(|t| !is(t))
                .map(|_| format!("{s} - HasValue")),
        );
        rows.extend(
            objects(&ex("has"))
                .filter(|t| !is(t))
                .map(|t| format!("{s} {t} Has")),
        );
        for t in objects(&ex("is")) {
            rows.extend(
                values
                    .iter()
                    .filter(|v| !same(&t, v))
                    .map(|v| format!("{s} {v} Is")),
            );
        }
        if objects(&sh("in")).next().is_some() {
            let first = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
            let list: Vec<String> = objects(first).collect();
            let outside = values.iter().filter(|v| !list.iter().any(|t| same(t, v)));
            rows.extend(outside.map(|v| format!("{s} {v} In")));
        }
    }
    let mut rows: Vec<String> = rows.iter().map(|r| r.replace(EX, "")).collect();
    rows.sort();
    rows
}

#[test]
fn validations_follow_the_blank_nodes_that_the_shapes_graph_shares_with_the_data() {
    let graphs = Graphs::named(&ex("shapes")).unwrap();
    let constraints = [
        "sh:hasValue _:x0",
        "sh:hasValue _:x1",
        "sh:hasValue <<( _:x2 ex:q ex:b )>>",
        "sh:in ex:list . ex:list rdf:rest rdf:nil ; rdf:first _:x3",
        "ex:is _:x0",
        "ex:has _:x1",
    ];
    let values = [
        "_:x0",
        "_:x1",
        "_:x3",
        "ex:c",
        "<<( _:x2 ex:q ex:b )>>",
        "<<( _:x0 ex:q ex:b )>>",
    ];
    // Updates, rebuilds because of other blank nodes, results where all and where some are shared.
    let mut found = [0u32; 4];
    for seed in 1..=40 {
        let mut rng = Rng(0x0466 * seed);
        let change = |g: &mut Graph, rng: &mut Rng| match rng.below(3) {
            0 => {
                let c = constraints[rng.below(constraints.len())];
                toggle_all(g, &format!("ex:shapes {{ ex:S {c} . }}"));
            }
            _ => {
                let s = ["ex:a", "ex:b", "_:x0"][rng.below(3)];
                toggle_all(
                    g,
                    &format!("{s} ex:p {} .", values[rng.below(values.len())]),
                );
            }
        };
        let mut g = Graph::new_multi(true);
        toggle_all(
            &mut g,
            &format!("ex:shapes {{ {COMPARE} ex:S sh:targetSubjectsOf ex:p ; sh:path ex:p . }}"),
        );
        change(&mut g, &mut rng);
        // Versions, and the numbers of those that each one contains.
        let mut versions = vec![(g.commit(""), BTreeSet::from([0]))];
        while versions.len() < 10 {
            let (i, j) = (rng.below(versions.len()), rng.below(versions.len()));
            let (version, before) = &versions[i];
            let (next, mut contained) = match rng.below(12) {
                0 => (version.without_history(), BTreeSet::from([i])),
                1..=4 => match chronograph_core::merge(version, &versions[j].0, "") {
                    Ok(merged) => (merged, before | &versions[j].1),
                    Err(_) => continue,
                },
                _ => {
                    let mut g = version.branch();
                    (0..1 + rng.below(3)).for_each(|_| change(&mut g, &mut rng));
                    (g.commit(""), before.clone())
                }
            };
            contained.insert(versions.len());
            versions.push((next, contained));
        }
        for (o, (origin, in_origin)) in versions.iter().enumerate() {
            let shapes = Shapes::from_snapshot_graphs(origin, &graphs).unwrap();
            for (d, (data, _)) in versions.iter().enumerate() {
                let v = Validator::build_with(data, &shapes, UpdatePolicy::Dynamic, None).unwrap();
                for (t, (target, in_target)) in versions.iter().enumerate().skip(d) {
                    let Ok(moved) = v.at(target) else { continue };
                    let what = format!("seed {seed}: shapes of {o}, data from {d} to {t}");
                    check_equal_to_fresh(&moved, &what);
                    let common = in_origin & in_target;
                    let behind =
                        |v: usize| common.iter().any(|&w| w != v && versions[w].1.contains(&v));
                    let last = common.iter().filter(|&&v| !behind(v));
                    let shared = last.flat_map(|&v| labels_in(&versions[v].0)).collect();
                    let mut rows: Vec<String> = moved
                        .results()
                        .iter()
                        .map(|r| {
                            let component =
                                r.constraint_component().replace(SH, "").replace(EX, "");
                            let component = component.replace("ConstraintComponent", "");
                            format!(
                                "{} {} {component}",
                                r.focus_node(),
                                r.value().unwrap_or("-")
                            )
                            .replace(EX, "")
                        })
                        .collect();
                    rows.sort();
                    assert_eq!(rows, compare_values(origin, target, &shared), "{what}");
                    let reason = moved.stats().reason.as_deref().unwrap_or_default();
                    found[0] += u32::from(moved.mode() == UpdateMode::Incremental);
                    found[1] += u32::from(reason.contains("other blank nodes"));
                    let all = labels_in(origin).is_subset(&shared);
                    found[2 + usize::from(all)] += u32::from(!rows.is_empty());
                }
            }
        }
    }
    assert!(found.iter().all(|&n| n > 100), "{found:?}");
}

// ---------------------------------------------------------------------------------------------
// Counts, checks of one node, explanations and imports.

#[test]
fn a_target_that_finds_nothing_shows_in_the_counts() {
    let shapes = shapes(
        "ex:A sh:targetClass ex:Person ; sh:property [ sh:path ex:name ; sh:minCount 1 ;
             sh:severity sh:Warning ] .
         ex:B sh:targetClass ex:Persom ; sh:nodeKind sh:Literal .
         ex:Off sh:targetClass ex:Person ; sh:deactivated true . ex:None sh:class ex:Person .",
    );
    let mut g = Graph::new_multi(true);
    load(&mut g, "ex:a a ex:Person . ex:b a ex:Person ; ex:name 1 .");
    let first = g.commit("");
    let v = Validator::build(&first, &shapes).unwrap();
    let counts = |v: &Validator| -> Vec<(String, u64)> {
        let counts = v.focus_node_counts().into_iter();
        counts.map(|(s, n)| (s.replace(EX, ""), n)).collect()
    };
    assert_eq!(counts(&v), [("A".to_string(), 2), ("B".to_string(), 0)]);
    let one = BTreeMap::from([(sh("Warning").as_str().into(), 1)]);
    assert_eq!(v.severity_counts(), &one);
    // Now the class of the second target has an instance, and the only warning is gone.
    let mut g = first.branch();
    toggle_all(&mut g, "ex:a ex:name 2 ; a ex:Persom .");
    let v = v.at(&g.commit("")).unwrap();
    assert_eq!(counts(&v), [("A".to_string(), 2), ("B".to_string(), 1)]);
    let one = BTreeMap::from([(sh("Violation").as_str().into(), 1)]);
    assert_eq!(v.severity_counts(), &one);
    check_equal_to_fresh(&v, "after the update");
}

#[test]
fn checks_of_a_node_are_those_of_a_validation_that_targets_it() {
    let bare: String = RICH
        .replace(
            "ex:Off a sh:NodeShape ; sh:targetClass ex:Person ;",
            "ex:Off",
        )
        .replace("a rdfs:Class , sh:NodeShape", "a sh:NodeShape")
        .lines()
        .filter(|l| !l.starts_with("  sh:target"))
        .collect::<Vec<_>>()
        .join("\n");
    let names = [
        "PersonShape",
        "WorksForCompany",
        "WorksForThing",
        "NamedShape",
        "CompanyShape",
        "EmployeeShape",
        "TagShape",
        "Student",
        "Off",
    ];
    let mut nodes: Vec<String> = (0..6).map(|i| ex(&format!("p{i}"))).collect();
    nodes.extend([
        ex("c0"),
        ex("c1"),
        ex("nobody"),
        "\"lit\"".into(),
        "_:none".into(),
    ]);
    let targets =
        "ex:p0 , ex:p1 , ex:p2 , ex:p3 , ex:p4 , ex:p5 , ex:c0 , ex:c1 , ex:nobody , \"lit\"";
    let each = names.map(|n| shapes(&format!("{bare} ex:{n} sh:targetNode {targets} .")));
    let rich = shapes(RICH);
    let pool = pool();
    let mut rng = Rng(0xC4EC_0C4E);
    let (mut model, mut found) = (BTreeSet::new(), 0);
    let mut snapshot = Graph::new_multi(true).commit("");
    let mut v = Validator::build_with(&snapshot, &rich, UpdatePolicy::Dynamic, None).unwrap();
    for _ in 0..12 {
        for _ in 0..25 {
            let t = &pool[rng.below(pool.len())];
            if !model.remove(t) {
                model.insert(t.clone());
            }
        }
        snapshot = commit(&snapshot, &model, "");
        v = v.at(&snapshot).unwrap();
        for (name, shapes) in names.iter().zip(&each) {
            let expected = Validator::build(&snapshot, shapes).unwrap();
            for node in &nodes {
                let results = v.check(node, &ex(name)).unwrap();
                if node == "_:none" {
                    let other = v.check(&ex("nobody"), &ex(name)).unwrap();
                    let components = |r: &[ValidationResult]| -> Vec<String> {
                        r.iter().map(|r| r.constraint_component().into()).collect()
                    };
                    assert_eq!(components(&results), components(&other));
                    continue;
                }
                assert_eq!(results, expected.results_for(node), "{name} {node}");
                assert!(*name != "Off" || results.is_empty());
                found += results.len();
            }
        }
    }
    assert!(found > 1000, "{found}");
    for (node, shape, why) in [
        (
            ex("p0"),
            ex("Nothing"),
            "is not a shape of the shapes graph",
        ),
        (ex("p0"), ex("Person"), "is not a shape of the shapes graph"),
        ("no node".into(), ex("NamedShape"), "no node"),
    ] {
        let e = v.check(&node, &shape).unwrap_err();
        assert!(matches!(e, Error::InvalidArgument(_)), "{e:?}");
        assert!(e.to_string().contains(why), "{e}");
    }
}

/// What a result says, and the same of all that explains it.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Why(Vec<String>, Vec<Why>);

fn why_by_asking(v: &Validator, r: &ValidationResult) -> Why {
    let reasons = v.explain(r).unwrap();
    let mut inside: Vec<Why> = reasons.iter().map(|r| why_by_asking(v, r)).collect();
    inside.sort();
    let path = r
        .path()
        .map(|p| p.as_predicate().unwrap_or("?").to_string());
    let value = r.value().map(str::to_string);
    let said = [r.focus_node(), r.source_shape(), r.constraint_component()].map(str::to_string);
    Why(said.into_iter().chain(path).chain(value).collect(), inside)
}

/// The same from the graph of a report, for the objects of `p` of `node`.
fn why_in_graph(report: &Dataset, node: &str, p: &str) -> Vec<Why> {
    let of = |node: &str, p: &str| -> Vec<String> {
        let quads = report.quads().iter();
        let quads =
            quads.filter(|q| q.subject().to_node_id() == node && q.predicate().as_str() == sh(p));
        quads.map(|q| q.object().to_node_id()).collect()
    };
    let results = of(node, p);
    let mut out: Vec<Why> = results
        .iter()
        .map(|r| {
            let said = [
                "focusNode",
                "sourceShape",
                "sourceConstraintComponent",
                "resultPath",
                "value",
            ];
            Why(
                said.iter().flat_map(|p| of(r, p)).collect(),
                why_in_graph(report, r, "detail"),
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn explanations_are_the_results_of_the_shapes_inside() {
    let mut rng = Rng(0x0DE7_A115);
    let nodes = "ex:n0 , ex:n1 , ex:n2 , ex:n3 , ex:n4";
    let (mut deep, mut explained) = (0, 0);
    for _ in 0..200 / ONE_IN {
        let checks = random_checks(&mut rng, 3, false);
        let mut ttl = String::new();
        let label = write_checks(&checks, &mut rng, &mut ttl);
        let outer = shapes(&format!(
            "{ttl} ex:S sh:targetNode {nodes} ; sh:node {label} ."
        ));
        let inner = shapes(&format!("{ttl} {label} sh:targetNode {nodes} ."));
        let mut g = Graph::new_multi(true);
        for _ in 0..6 {
            let [s, o] = [0, 0].map(|_| ex(&format!("n{}", rng.below(5))));
            toggle(&mut g, [&s, &o, &ex(["p", "q"][rng.below(2)])]);
        }
        let data = g.commit("");
        let v = Validator::build(&data, &outer).unwrap();
        let alone = Validator::build(&data, &inner).unwrap();
        for r in v.results().iter() {
            // (Two constraints of one component can give the same result, which explains once.)
            let mut expected = alone.results_for(r.focus_node());
            expected.dedup();
            assert_eq!(v.explain(r).unwrap(), expected, "{ttl}");
            assert_eq!(r.value(), Some(r.focus_node()));
            explained += 1;
        }
        let mut expected: Vec<Why> = v.results().iter().map(|r| why_by_asking(&v, r)).collect();
        expected.sort();
        deep += expected
            .iter()
            .flat_map(|w| &w.1)
            .filter(|w| !w.1.is_empty())
            .count();
        let details = v.report_with_details().unwrap();
        assert_eq!(details.results(), v.report().results());
        let graph = details.to_dataset().unwrap();
        let mut quads = graph.quads().iter();
        let top = quads
            .find(|q| q.object().to_node_id() == sh("ValidationReport"))
            .unwrap();
        assert_eq!(
            why_in_graph(&graph, &top.subject().to_node_id(), "result"),
            expected
        );
    }
    assert!(
        explained > 200 / ONE_IN && deep > 20 / ONE_IN,
        "{explained} {deep}"
    );
}

#[test]
fn explanations_follow_the_meaning_of_each_component() {
    let shapes = shapes(
        "ex:A sh:path ex:p ; sh:minCount 1 . ex:B sh:path ex:q ; sh:minCount 1 . ex:C sh:class ex:C .
         ex:NA sh:property ex:A . ex:NB sh:property ex:B .
         ex:And sh:targetNode ex:none , ex:p , ex:pq ; sh:and ( ex:A ex:B ) .
         ex:Or sh:targetNode ex:none , ex:p , ex:pq ; sh:or ( ex:A ex:B ) .
         ex:Xone sh:targetNode ex:none , ex:p , ex:pq ; sh:xone ( ex:A ex:B ) .
         ex:Not sh:targetNode ex:none , ex:p , ex:pq ; sh:not ex:A .
         ex:Two sh:targetNode ex:none ; sh:node ex:NA , ex:NB , ex:C .
         ex:Min sh:targetNode ex:pq ; sh:path ex:r ; sh:qualifiedValueShape ex:C ; sh:qualifiedMinCount 2 .
         ex:Max sh:targetNode ex:pq ; sh:path ex:r ; sh:qualifiedValueShape ex:C ; sh:qualifiedMaxCount 0 .",
    );
    let mut g = Graph::new_multi(true);
    load(
        &mut g,
        "ex:p ex:p 1 . ex:pq ex:p 1 ; ex:q 1 ; ex:r ex:c , ex:d . ex:c a ex:C .",
    );
    let v = Validator::build(&g.commit(""), &shapes).unwrap();
    let mut found = BTreeMap::new();
    for r in v.results().iter() {
        let key = [r.source_shape(), r.focus_node()]
            .map(|s| s.replace(EX, ""))
            .join(" ");
        assert!(
            found
                .insert(key, rows(&v.explain(r).unwrap()))
                .is_none_or(|_| true)
        );
    }
    let (a, b) = ("none <p> - MinCount - -", "none <q> - MinCount - -");
    let expected: [(&str, &[&str]); 9] = [
        ("And none", &[a, b]),
        ("And p", &["p <q> - MinCount - -"]),
        ("Or none", &[a, b]),
        ("Xone none", &[a, b]),
        ("Xone pq", &[]),
        ("Not p", &[]),
        ("Not pq", &[]),
        ("Two none", &[a, b, "none - none Class - -"]),
        ("Max pq", &[]),
    ];
    for (key, rows) in expected {
        assert_eq!(found[key], rows, "{key}");
    }
    assert_eq!(found["Min pq"], ["d - d Class - -"]);
    assert_eq!(found.len(), 10, "{found:?}");
    let e = v.explain_failure(&ex("p"), &ex("Zzz"), &sh("NodeConstraintComponent"), None);
    assert!(matches!(e, Err(Error::InvalidArgument(_))));
}

#[test]
fn a_value_that_is_gone_is_not_explained() {
    // `ex:b` never has what the shapes inside want, but `ex:a` does not always lead to it.
    let shapes = shapes(
        "ex:P sh:path ex:p ; sh:minCount 1 . ex:Q sh:path ex:q ; sh:minCount 1 .
         ex:In sh:property ex:P , ex:Q .
         ex:Node sh:targetNode ex:a ; sh:path ex:p ; sh:node ex:In .
         ex:And sh:targetNode ex:a ; sh:path ( ex:p ex:p ) ; sh:and ( ex:P ex:Q ) .
         ex:Or sh:targetNode ex:a ; sh:path [ sh:alternativePath ( ex:p ex:q ) ] ; sh:or ( ex:P ex:Q ) .
         ex:Xone sh:targetNode ex:a ; sh:path ex:p ; sh:xone ( ex:P ex:Q ) .
         ex:Itself sh:targetNode ex:b ; sh:node ex:In .",
    );
    let mut g = Graph::new_multi(true);
    toggle_all(
        &mut g,
        "ex:a ex:p ex:b , ex:m . ex:m ex:p ex:b . ex:b ex:r 1 .",
    );
    let before = Validator::build(&g.commit(""), &shapes).unwrap();
    toggle_all(
        &mut g,
        "ex:a ex:p ex:b , ex:m . ex:a ex:p ex:d . ex:d ex:p 1 ; ex:q 1 .",
    );
    let after = before.at(&g.commit("")).unwrap();
    let results = before.results();
    let results = results.iter().filter(|r| r.value() == Some(&ex("b")));
    let mut asked = BTreeSet::new();
    for r in results {
        let shape = r.source_shape().replace(EX, "");
        assert!(!before.explain(r).unwrap().is_empty(), "{shape}");
        let still = shape == "Itself";
        assert_eq!(!after.explain(r).unwrap().is_empty(), still, "{shape}");
        asked.insert(shape);
    }
    let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
    assert_eq!(asked, ["And", "Itself", "Node", "Or", "Xone"]);
    // The value of a node shape is the focus node and no other.
    let component = sh("NodeConstraintComponent");
    let other = after.explain_failure(&ex("a"), &ex("Itself"), &component, Some(&ex("b")));
    assert_eq!(other.unwrap(), []);
}

#[test]
fn details_of_recursive_shapes_end() {
    // Each of the three knows the next one and none has a name.
    let shapes = shapes(
        "ex:S sh:targetNode ex:a ; sh:property ex:Knows , ex:Named .
         ex:Knows sh:path ex:knows ; sh:node ex:S . ex:Named sh:path ex:name ; sh:minCount 1 .",
    );
    let mut g = Graph::new_multi(true);
    load(
        &mut g,
        "ex:a ex:knows ex:b . ex:b ex:knows ex:c . ex:c ex:knows ex:a .",
    );
    let v = Validator::build(&g.commit(""), &shapes).unwrap();
    let node = v
        .results()
        .iter()
        .find(|r| r.value().is_some())
        .unwrap()
        .clone();
    assert_eq!(
        rows(&v.explain(&node).unwrap()),
        ["b <knows> c Node - -", "b <name> - MinCount - -"]
    );
    let graph = v.report_with_details().unwrap().to_dataset().unwrap();
    let count = |p: &str| {
        let of_p = graph
            .quads()
            .iter()
            .filter(|q| q.predicate().as_str() == sh(p));
        of_p.count()
    };
    // Two results: `a` has no name, and it knows `b`, which has none and knows `c`, which has none and
    // knows `a`, which has none. That `c` knows `a` is explained by the second result as well, which
    // would lead back. So five results are inside, each of which explains one other.
    assert_eq!(
        (count("result"), count("focusNode"), count("detail")),
        (2, 7, 5)
    );
}

#[test]
fn details_lead_from_every_result_to_a_reason_and_never_back() {
    let recursive = [
        "ex:S sh:property [ sh:path ex:p ; sh:node ex:S ] , [ sh:path ex:q ; sh:minCount 1 ] .",
        "ex:S sh:and ( [ sh:path ex:q ; sh:minCount 1 ] [ sh:path ex:p ; sh:node ex:S ] ) .",
        "ex:S sh:or ( [ sh:path ex:q ; sh:minCount 1 ] [ sh:path ex:p ; sh:node ex:S ; sh:minCount 1 ] ) .",
        "ex:S sh:property [ sh:path ex:p ; sh:qualifiedValueShape ex:S ; sh:qualifiedMinCount 1 ] ,
            [ sh:path ex:p ; sh:node ex:S ] .",
    ];
    let mut rng = Rng(0x0947_C1C1);
    let mut inside = 0;
    for round in 0..200 / ONE_IN {
        let shapes = shapes(&format!(
            "{} ex:S sh:targetNode ex:n0 , ex:n1 , ex:n2 , ex:n3 , ex:n4 .",
            recursive[round % recursive.len()]
        ));
        let mut g = Graph::new_multi(true);
        for i in 0..9 {
            let [s, o] = [0, 0].map(|_| ex(&format!("n{}", rng.below(5))));
            toggle(&mut g, [&s, &o, &ex(if i < 7 { "p" } else { "q" })]);
        }
        let v = Validator::build(&g.commit(""), &shapes).unwrap();
        let graph = v.report_with_details().unwrap().to_dataset().unwrap();
        // Every description of a result with what it says, and its details.
        let mut says: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
        let mut details: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut tops = Vec::new();
        for q in graph.quads().iter() {
            let [s, o] = [q.subject().to_node_id(), q.object().to_node_id()];
            match q.predicate().as_str() {
                p if p == sh("detail") => details.entry(s).or_default().push(o),
                p if p == sh("result") => tops.push(o),
                p => {
                    says.entry(s).or_default().insert((p.to_string(), o));
                }
            }
        }
        assert_eq!(tops.len(), v.results().len());
        for top in says
            .keys()
            .filter(|n| says[*n].iter().any(|(p, _)| *p == sh("focusNode")))
        {
            let mut seen = BTreeSet::new();
            let mut open: Vec<&String> = details.get(top).into_iter().flatten().collect();
            while let Some(n) = open.pop() {
                assert_ne!(says[n], says[top], "{round}");
                if seen.insert(n) {
                    open.extend(details.get(n).into_iter().flatten());
                }
            }
            let end = |n: &String| {
                let mut said = says[n].iter();
                !details.contains_key(n)
                    && said.any(|(_, o)| o.ends_with("MinCountConstraintComponent"))
            };
            assert!(end(top) || seen.iter().any(|n| end(n)), "{round}");
            inside += seen.len();
        }
    }
    assert!(inside > 200, "{inside}");

    // Whatever the node is called from which one comes to the cycle.
    let both = shapes(&format!(
        "{} ex:S sh:targetNode ex:a , ex:d , ex:0d .",
        recursive[1]
    ));
    let mut g = Graph::new_multi(true);
    load(
        &mut g,
        "ex:a ex:p ex:b . ex:b ex:q 1 ; ex:p ex:a . ex:d ex:q 1 ; ex:p ex:b . ex:0d ex:q 1 ; ex:p ex:b .",
    );
    let v = Validator::build(&g.commit(""), &both).unwrap();
    let graph = v.report_with_details().unwrap().to_dataset().unwrap();
    let top = graph
        .quads()
        .iter()
        .find(|q| q.predicate().as_str() == sh("result"));
    let mut found = Vec::new();
    let mut open = why_in_graph(&graph, &top.unwrap().subject().to_node_id(), "result");
    assert_eq!(open.len(), 3);
    for why in &mut open {
        let mut inside = vec![&*why];
        while let Some(w) = inside.pop() {
            if w.0.contains(&sh("MinCountConstraintComponent")) {
                found.push([&why.0[0], &w.0[0]].map(|n| n.replace(EX, "")).join(" "));
            }
            inside.extend(&w.1);
        }
    }
    found.sort();
    found.dedup();
    assert_eq!(found, ["0d a", "a a", "d a"]);
}

/// The parts of a shapes graph, none of which has a blank node of another one.
fn parts(ttl: &str) -> Vec<&str> {
    ttl.trim().split("\n\n").collect()
}

#[test]
fn imports_are_what_one_document_with_all_of_them_is() {
    let parts = parts(RICH);
    let mut rng = Rng(0x01AB_0127);
    let whole = shapes(RICH);
    let pool = pool();
    let graph =
        |ttl: &str| ShapesGraph::parse(&format!("{PREFIXES}{ttl}"), Format::Turtle, None).unwrap();
    let iri = |i: usize| ex(&format!("part{i}"));
    let mut refused = 0;
    for round in 0..20 {
        // A tree of the parts, and links to anywhere, themselves included.
        let mut links: Vec<Vec<usize>> = vec![Vec::new(); parts.len()];
        for i in 1..parts.len() {
            links[rng.below(i)].push(i);
            links[rng.below(parts.len())].push(rng.below(parts.len()));
        }
        let says = |i: usize| -> String {
            let list: Vec<String> = links[i].iter().map(|j| format!("ex:part{j}")).collect();
            if list.is_empty() {
                return parts[i].to_string();
            }
            format!("{} ex:part{i} owl:imports {} .", parts[i], list.join(" , "))
        };
        // Documents and snapshots, all given to the first or half of them to another one.
        let docs: Vec<(String, ShapesGraph)> = (0..parts.len())
            .map(|i| {
                let doc = if rng.below(2) == 0 {
                    graph(&says(i))
                } else {
                    let snapshot = labelled(&says(i));
                    ShapesGraph::from_snapshot(&snapshot, &Graphs::default()).unwrap()
                };
                (iri(i), doc)
            })
            .collect();
        let joined = docs[0].1.with_imports(docs.iter().cloned()).unwrap();
        let joined = Shapes::compile(&joined).unwrap();
        assert_eq!(joined.missing_imports(), []);
        assert_eq!(joined.shape_count(), whole.shape_count());
        assert_eq!(joined.targeted_shapes(), whole.targeted_shapes());
        let mut model = BTreeSet::new();
        (0..40 + round).for_each(|_| {
            model.insert(pool[rng.below(pool.len())].clone());
        });
        let data = commit(&Graph::new_multi(true).commit(""), &model, "");
        let results = [&joined, &whole].map(|s| {
            let v = Validator::build(&data, s).unwrap();
            let mut all = rows(&v.results());
            all.sort();
            all
        });
        assert_eq!(results[0], results[1]);
        assert!(!results[0].is_empty());
        // Without one of them it is missing, and so is what only it leads to.
        let gone = 1 + rng.below(parts.len() - 1);
        let rest = docs.iter().filter(|(name, _)| *name != iri(gone)).cloned();
        match Shapes::compile(&docs[0].1.with_imports(rest).unwrap()) {
            Ok(some) => assert_eq!(some.missing_imports(), [iri(gone).into()]),
            // The others can need a shape of it.
            Err(e) => {
                let why = format!("(imports that were not given: {})", iri(gone));
                assert!(e.to_string().ends_with(&why), "{e}");
                refused += 1;
            }
        }
    }
    assert!((1..20).contains(&refused), "{refused}");
}

#[test]
fn only_what_was_read_counts_as_read() {
    let graph = |ttl: &str, base: Option<&str>| {
        ShapesGraph::parse(&format!("{PREFIXES}{ttl}"), Format::Turtle, base).unwrap()
    };
    let given = |docs: &[(&str, &str)]| -> Vec<(String, ShapesGraph)> {
        let docs = docs.iter();
        docs.map(|(n, ttl)| (ex(n), graph(ttl, None))).collect()
    };
    let of = |g: &ShapesGraph, docs: &[(&str, &str)]| {
        let shapes = Shapes::compile(&g.with_imports(given(docs)).unwrap()).unwrap();
        let missing = shapes.missing_imports().iter();
        let missing: Vec<String> = missing.map(|m| m.replace(EX, "")).collect();
        (shapes.shape_count(), missing.join(" "))
    };
    // What a graph says about the imports of another one does not read that one.
    let b = ("b", "ex:b owl:imports ex:c .");
    let c = (
        "c",
        "ex:S sh:targetNode ex:x ; sh:path ex:p ; sh:minCount 1 .",
    );
    for (a, base) in [
        ("ex:a owl:imports ex:b . ex:c owl:imports ex:d .", None),
        ("[] owl:imports ex:b . ex:c owl:imports ex:d .", None),
        ("ex:a owl:imports ex:b . ex:c owl:imports ex:d .", Some("a")),
    ] {
        let a = graph(a, base.map(ex).as_deref());
        assert_eq!(of(&a, &[b, c, ("d", "")]), (1, String::new()));
        assert_eq!(of(&a, &[b]), (0, "c d".into()));
    }
    let repeats = (
        "b",
        "ex:b owl:imports ex:c , ex:e . ex:c owl:imports ex:d .",
    );
    let e = ("e", "ex:e owl:imports ex:c .");
    let a = graph("ex:a owl:imports ex:b .", None);
    assert_eq!(of(&a, &[repeats, e, c]), (1, "d".into()));

    // A graph that its imports import is not read again: with two lists `ex:P` would be ill-formed.
    let p = "ex:P sh:targetNode ex:x ; sh:path ( ex:p ex:q ) ; sh:minCount 1 .";
    let blank = format!("[] a owl:Ontology ; owl:imports ex:b . {p}");
    let named = format!("ex:a owl:imports ex:b . ex:b owl:imports ex:a . {p}");
    let back = ("b", "ex:b owl:imports ex:a .");
    let data = labelled(&format!("GRAPH ex:a {{ {blank} }}"));
    let selected = Graphs::named(&ex("a")).unwrap();
    for a in [
        graph(&blank, Some(&ex("a"))),
        graph(&blank, Some(&ex("a#top"))),
        graph(&named, Some(&ex("a"))),
        graph(&format!("ex:a owl:imports ex:b . {p}"), None),
        ShapesGraph::from_snapshot(&data, &selected).unwrap(),
    ] {
        assert_eq!(of(&a, &[("a", &blank), back]), (1, String::new()));
        assert_eq!(of(&a, &[back]), (1, String::new()));
    }
}

#[test]
fn imports_have_imports_and_blank_nodes_of_their_own() {
    let graph =
        |ttl: &str| ShapesGraph::parse(&format!("{PREFIXES}{ttl}"), Format::Turtle, None).unwrap();
    // The same label four times: in the shapes, in two imports and in the data.
    let c = graph("_:b sh:targetNode ex:c ; sh:path ex:p ; sh:hasValue _:b .");
    let b = graph(
        "<urn:b> owl:imports <urn:c> , <urn:d> . _:b sh:targetNode ex:b ; sh:path ex:p ; sh:hasValue _:b .",
    );
    let b = b.with_imports([("urn:c".to_string(), c.clone())]).unwrap();
    let a =
        "<urn:a> owl:imports <urn:b> . _:b sh:targetNode ex:a ; sh:path ex:p ; sh:hasValue _:b .";
    let import = [("urn:b".to_string(), b)];
    let data = labelled(&format!(
        "ex:a ex:p _:b . ex:b ex:p _:b . ex:c ex:p _:b . ex:shapes {{ {a} }}"
    ));
    let check = |shapes: &ShapesGraph, expected: &[&str]| {
        let shapes = Shapes::compile(&shapes.with_imports(import.clone()).unwrap()).unwrap();
        assert_eq!(shapes.missing_imports(), ["urn:d".into()]);
        assert_eq!(shapes.shape_count(), 3);
        let v = Validator::build(&data, &shapes).unwrap();
        assert_eq!(rows(&v.results()), expected);
        for r in v.results().iter() {
            assert_eq!(
                v.check(r.focus_node(), r.source_shape()).unwrap(),
                std::slice::from_ref(r)
            );
        }
        // Three blank nodes, none of them called as another one.
        let used = v
            .shapes()
            .targeted_shapes()
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(used.len(), 3);
    };
    let [of_a, of_b, of_c] = ["a", "b", "c"].map(|n| format!("{n} <p> - HasValue - -"));
    check(&graph(a), &[&of_a, &of_b, &of_c]);
    // The graph that is in the data shares its node, its imports share none.
    let named = Graphs::named(&ex("shapes")).unwrap();
    let shared = ShapesGraph::from_snapshot(&data, &named).unwrap();
    check(&shared, &[&of_b, &of_c]);
    let e = graph(a)
        .with_imports([("relative".to_string(), c)])
        .unwrap_err();
    assert!(e.to_string().contains("not an absolute IRI"), "{e}");
}

//! SHACL validation and its incremental revalidation: randomized version histories against a
//! fresh validation of every version, and targeted cases for paths, targets, the class
//! hierarchy, policies, budgets, statistics, sharing, named graphs, reports and errors.

use std::collections::{BTreeMap, BTreeSet};

use chronograph_core::datalog::DatalogOptions;
use chronograph_core::ontology::{Profile, Reasoner};
use chronograph_core::rdf::{self, Dataset, Format, Graphs, ParseOptions, Quad, RdfView};
use chronograph_core::shacl::{Path, Shapes, ValidationResult, Validator};
use chronograph_core::{Error, Graph, Snapshot, UpdateMode, UpdatePolicy, Value};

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
    let shapes = shapes(RICH);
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
}

#[test]
fn updates_that_reach_most_focus_nodes_rebuild_with_a_reason() {
    // Every member reaches every other member through the club: one new member affects all.
    let s = shapes(
        "ex:S a sh:NodeShape ; sh:targetSubjectsOf ex:memberOf ;
           sh:property [ sh:path ( ex:memberOf [ sh:inversePath ex:memberOf ] ) ;
                         sh:maxCount 400 ] .",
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
    assert_eq!(v2.mode(), UpdateMode::Rebuild);
    assert!(
        v2.stats().reason.as_deref().unwrap().contains("budget"),
        "{:?}",
        v2.stats()
    );
    check_equal_to_fresh(&v2, "budget");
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
                    if !name.starts_with("ok/") && why.contains("not well-formed: shape ") => {}
                Err(e) => wrong.push(format!("{name} ({k}): {e}")),
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let count = |group: &str| cases.iter().filter(|(n, _)| n.starts_with(group)).count();
    assert_eq!((count("ok/"), count("ill/"), count("beyond/")), (9, 93, 12));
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
        ("ex:A sh:node ex:A .", "recursive (http://example.org/A -> "),
        (
            "ex:A sh:property [ sh:path ex:p ; sh:or ( ex:B ) ] . ex:B sh:not ex:A .",
            " -> http://example.org/B -> http://example.org/A",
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
    for forwards in [true, false] {
        let deepest = chain(256, forwards).unwrap();
        assert_eq!(deepest.shape_count(), 256);
        let v = Validator::build(&data, &deepest).unwrap();
        assert_eq!(v.result_count(), 255);
        let e = chain(257, forwards).unwrap_err();
        assert!(e.to_string().contains("more than 256 levels"), "{e}");
    }
}

#[test]
fn ill_formed_shapes_graphs_are_rejected() {
    for (ttl, needle) in [
        (
            "ex:A a sh:NodeShape ; sh:targetNode ex:x ; sh:node ex:B . ex:B sh:node ex:A .",
            "recursive",
        ),
        (
            "ex:A a sh:NodeShape ; sh:targetNode ex:x ;
               sh:property [ sh:path ex:p ; sh:node ex:A ] .",
            "recursive",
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

//! Fresh SHACL validation against incremental revalidation (`cargo run --release -p
//! chronograph-core --example shacl_updates [--quick]`).
//!
//! A generated people-and-organizations dataset (20,000 people and 50 organizations, about
//! 125,000 triples; 2,000 people with `--quick`) is validated against four shapes: people
//! (targeted by class, including the subclass `ex:Employee`) need one string name, a
//! well-formed email (`sh:pattern`), an integer age in range, and acquaintances that are people
//! with an email (`sh:node`); employees work for exactly one organization that has a name
//! (a sequence path); organizations need a name and an employee (an inverse path). Every
//! fortieth email is malformed, every fiftieth person has no name, and so on, so the base
//! version has results. Every fourth person knows person 0.
//!
//! Batches of 1 to 10,000 random triple insertions or deletions (at most an eighth of the
//! triples), each over 5 scenarios (3 with `--quick`; sibling branches of one base version), and
//! three single-triple scenarios that reach further (an organization's name, person 0's email, the
//! subclass axiom) are timed with `Validator::at` from the base validator (dynamic and conservative
//! policies) and a fresh `Validator::build_with` on the same target. Outside the timed sections, every
//! update is checked against the fresh validation. Medians over the scenarios; the ratio is
//! the fresh time divided by the dynamic update's time; `affected` counts the (shape, focus
//! node) pairs revalidated, `results` the results gained or lost, `copied` the result-map
//! nodes an incremental update wrote (`-` if no update stayed incremental), `work` the
//! dynamic update's work units (with the rebuild, if it fell back to one).
//!
//! The same changes are then timed with rules of the same kind that are SPARQL queries
//! (`sh:sparql`, and a constraint component with an `ASK` query for the emails).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use chronograph_core::rdf::{self, Format, Literal, ParseOptions, Term};
use chronograph_core::shacl::{Shapes, Validator};
use chronograph_core::{Graph, Snapshot, UpdateMode, UpdatePolicy, Value};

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

const EX: &str = "http://example.org/";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const SUBCLASS_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";

const SHAPES: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix ex: <http://example.org/> .

ex:PersonShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:maxCount 1 ; sh:datatype xsd:string ] ;
  sh:property [ sh:path ex:email ; sh:maxCount 2 ; sh:pattern "^[a-z0-9.]+@[a-z0-9]+(\\.[a-z0-9]+)+$" ] ;
  sh:property [ sh:path ex:age ; sh:datatype xsd:integer ; sh:minInclusive 0 ; sh:maxInclusive 130 ] ;
  sh:property [ sh:path ex:knows ; sh:class ex:Person ; sh:node ex:ContactShape ] .

ex:ContactShape a sh:NodeShape ;
  sh:property [ sh:path ex:email ; sh:minCount 1 ] .

ex:EmployeeShape a sh:NodeShape ;
  sh:targetClass ex:Employee ;
  sh:property [ sh:path ex:worksFor ; sh:minCount 1 ; sh:maxCount 1 ; sh:class ex:Organization ] ;
  sh:property [ sh:path ( ex:worksFor ex:name ) ; sh:minCount 1 ] .

ex:OrganizationShape a sh:NodeShape ;
  sh:targetClass ex:Organization ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:maxCount 1 ] ;
  sh:property [ sh:path [ sh:inversePath ex:worksFor ] ; sh:minCount 1 ] .
"#;

const QUERIES: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix ex: <http://example.org/> .

ex:queries sh:declare [ sh:prefix "ex" ; sh:namespace "http://example.org/"^^xsd:anyURI ] .

ex:PersonShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:sparql [ sh:prefixes ex:queries ; sh:select
    "SELECT $this (COUNT(?name) AS ?value) { OPTIONAL { $this ex:name ?name } } GROUP BY $this HAVING (COUNT(?name) != 1)" ] ;
  sh:sparql [ sh:prefixes ex:queries ; sh:select
    "SELECT $this ?value { $this ex:age ?value FILTER (?value < 0 || ?value > 130) }" ] ;
  sh:sparql [ sh:prefixes ex:queries ; sh:select
    "SELECT $this ?value { $this ex:knows ?value FILTER NOT EXISTS { ?value ex:email ?email } }" ] ;
  sh:property [ sh:path ex:email ; ex:matches "^[a-z0-9.]+@[a-z0-9]+(\\.[a-z0-9]+)+$" ] .

ex:EmployeeShape a sh:NodeShape ;
  sh:targetClass ex:Employee ;
  sh:sparql [ sh:prefixes ex:queries ; sh:select
    "SELECT $this { FILTER NOT EXISTS { $this ex:worksFor/ex:name ?name } }" ] .

ex:OrganizationShape a sh:NodeShape ;
  sh:targetClass ex:Organization ;
  sh:sparql [ sh:prefixes ex:queries ; sh:select
    "SELECT $this { FILTER NOT EXISTS { $this ex:name ?name . ?employee ex:worksFor $this } }" ] .

ex:MatchesComponent a sh:ConstraintComponent ;
  sh:parameter [ sh:path ex:matches ; sh:datatype xsd:string ] ;
  sh:validator [ a sh:SPARQLAskValidator ; sh:ask "ASK { FILTER REGEX(STR($value), $matches) }" ] .
"#;

type Triple = (String, String, String);

fn ex(local: &str) -> String {
    format!("{EX}{local}")
}

fn person(i: usize) -> String {
    format!("{EX}person/{i}")
}

fn org(k: usize) -> String {
    format!("{EX}org/{k}")
}

fn string(s: &str) -> String {
    Term::from(Literal::string(s)).to_node_id()
}

fn integer(n: usize) -> String {
    Term::from(Literal::typed(&n.to_string(), XSD_INTEGER).unwrap()).to_node_id()
}

/// The triples of the dataset as node IDs, sorted.
fn generate(people: usize, orgs: usize, seed: u64) -> Vec<Triple> {
    let mut rng = Rng(seed);
    let mut t = BTreeSet::new();
    t.insert((ex("Employee"), SUBCLASS_OF.to_string(), ex("Person")));
    for k in 0..orgs {
        t.insert((org(k), RDF_TYPE.to_string(), ex("Organization")));
        t.insert((org(k), ex("name"), string(&format!("Organization {k}"))));
    }
    for i in 0..people {
        let p = person(i);
        let class = if i % 3 == 0 { "Employee" } else { "Person" };
        t.insert((p.clone(), RDF_TYPE.to_string(), ex(class)));
        if i % 50 != 7 {
            t.insert((p.clone(), ex("name"), string(&format!("Person {i}"))));
        }
        let email = if i % 40 == 3 {
            format!("person{i}-at-example.org")
        } else {
            format!("person{i}@example.org")
        };
        t.insert((p.clone(), ex("email"), string(&email)));
        let age = if i % 97 == 5 { 150 } else { 10 + rng.below(90) };
        t.insert((p.clone(), ex("age"), integer(age)));
        for _ in 0..2 {
            let j = rng.below(people);
            if j != i {
                t.insert((p.clone(), ex("knows"), person(j)));
            }
        }
        if i % 4 == 1 {
            t.insert((p.clone(), ex("knows"), person(0)));
        }
        if class == "Employee" {
            t.insert((p.clone(), ex("worksFor"), org(rng.below(orgs))));
        }
    }
    t.into_iter().collect()
}

fn ntriples(triples: &[Triple]) -> String {
    let term = |id: &str| {
        if id.starts_with('"') {
            id.to_string()
        } else {
            format!("<{id}>")
        }
    };
    let mut out = String::new();
    for (s, p, o) in triples {
        out.push_str(&format!("<{s}> <{p}> {} .\n", term(o)));
    }
    out
}

/// The base version and what batches need to edit it: its triples and the number of triples
/// each node is in (an RDF graph holds no node without triples).
struct Base {
    snapshot: Snapshot,
    triples: Vec<Triple>,
    present: BTreeSet<Triple>,
    degree: HashMap<String, usize>,
    people: usize,
}

impl Base {
    fn new(people: usize, orgs: usize) -> Base {
        let triples = generate(people, orgs, 0x5AC1_0069);
        let snapshot = rdf::parse(
            &ntriples(&triples),
            Format::NTriples,
            &ParseOptions::default(),
            "base",
        )
        .unwrap();
        let mut degree = HashMap::new();
        for (s, _, o) in &triples {
            *degree.entry(s.clone()).or_insert(0) += 1;
            *degree.entry(o.clone()).or_insert(0) += 1;
        }
        let present = triples.iter().cloned().collect();
        Base {
            snapshot,
            triples,
            present,
            degree,
            people,
        }
    }

    /// A version with `inserts` new triples and `deletes` removed ones.
    fn edit(&self, inserts: &[Triple], deletes: &[Triple]) -> Snapshot {
        let mut g: Graph = self.snapshot.branch();
        let mut degree: HashMap<&str, isize> = HashMap::new();
        for (s, p, o) in deletes {
            g.remove_parallel_edge(s, o, p).unwrap();
            *degree.entry(s).or_insert(0) -= 1;
            *degree.entry(o).or_insert(0) -= 1;
        }
        for (s, p, o) in inserts {
            for n in [s, o] {
                if !g.has_node(n) {
                    g.add_node(n).unwrap();
                }
                *degree.entry(n).or_insert(0) += 1;
            }
            g.add_parallel_edge(s, o, Some(p), 1, std::iter::empty::<(&str, Value)>())
                .unwrap();
        }
        for (n, change) in degree {
            let before = self.degree.get(n).copied().unwrap_or(0) as isize;
            if before + change == 0 && g.has_node(n) {
                g.remove_node(n).unwrap();
            }
        }
        g.commit("batch")
    }

    /// A random new triple: an acquaintance, a second email (one in four malformed), a second
    /// name, a second age, or a new person without a name.
    fn random_insert(&self, rng: &mut Rng, fresh: &mut usize) -> Triple {
        loop {
            let p = person(rng.below(self.people));
            *fresh += 1;
            let n = *fresh;
            let t = match rng.below(5) {
                0 => (p, ex("knows"), person(rng.below(self.people))),
                1 if n.is_multiple_of(4) => {
                    (p, ex("email"), string(&format!("new{n}.example.org")))
                }
                1 => (p, ex("email"), string(&format!("new{n}@example.org"))),
                2 => (p, ex("name"), string(&format!("Alias {n}"))),
                3 => (p, ex("age"), integer(rng.below(140))),
                _ => (person(self.people + n), RDF_TYPE.to_string(), ex("Person")),
            };
            if t.0 != t.2 && !self.present.contains(&t) {
                return t;
            }
        }
    }

    fn batch(&self, insert: bool, size: usize, rng: &mut Rng, fresh: &mut usize) -> Snapshot {
        let mut chosen = BTreeSet::new();
        while chosen.len() < size {
            let t = if insert {
                self.random_insert(rng, fresh)
            } else {
                self.triples[rng.below(self.triples.len())].clone()
            };
            if t.1 != SUBCLASS_OF {
                chosen.insert(t);
            }
        }
        let chosen: Vec<Triple> = chosen.into_iter().collect();
        if insert {
            self.edit(&chosen, &[])
        } else {
            self.edit(&[], &chosen)
        }
    }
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

struct Row {
    fresh: Vec<Duration>,
    dynamic: Vec<Duration>,
    conservative: Vec<Duration>,
    /// Scenarios, and those that stayed incremental under each policy.
    scenarios: usize,
    incremental: [usize; 2],
    affected: Vec<u64>,
    results: Vec<u64>,
    copied: Vec<u64>,
    work: Vec<u64>,
    /// Rebuilds by policy, with the first reason.
    reasons: BTreeMap<&'static str, (usize, String)>,
}

impl Row {
    fn new() -> Row {
        Row {
            fresh: Vec::new(),
            dynamic: Vec::new(),
            conservative: Vec::new(),
            scenarios: 0,
            incremental: [0, 0],
            affected: Vec::new(),
            results: Vec::new(),
            copied: Vec::new(),
            work: Vec::new(),
            reasons: BTreeMap::new(),
        }
    }

    /// Times one scenario and checks both updates against the fresh validation.
    fn measure(&mut self, base: &[&Validator; 2], target: &Snapshot, shapes: &Shapes) {
        let t = Instant::now();
        let moved = base[0].at(target).unwrap();
        self.dynamic.push(t.elapsed());
        let t = Instant::now();
        let conservative = base[1].at(target).unwrap();
        self.conservative.push(t.elapsed());
        let t = Instant::now();
        let fresh = Validator::build_with(target, shapes, UpdatePolicy::Dynamic, None).unwrap();
        self.fresh.push(t.elapsed());
        assert_eq!(moved.results(), fresh.results());
        assert_eq!(conservative.results(), fresh.results());
        self.scenarios += 1;
        let s = moved.stats();
        if moved.mode() == UpdateMode::Incremental {
            self.incremental[0] += 1;
            self.copied.push(s.copied_blocks);
            self.affected.push(s.affected_focus_nodes);
        } else if let Some(r) = &s.reason {
            self.note("dynamic", r);
        }
        if conservative.mode() == UpdateMode::Incremental {
            self.incremental[1] += 1;
        } else if let Some(r) = &conservative.stats().reason {
            self.note("conservative", r);
        }
        self.results.push(s.inserted_results + s.removed_results);
        self.work.push(s.work);
    }

    /// Counts the rebuilds of a policy, keeping the first reason as an example.
    fn note(&mut self, policy: &'static str, reason: &str) {
        let entry = self
            .reasons
            .entry(policy)
            .or_insert((0, reason.to_string()));
        entry.0 += 1;
    }

    fn print(self, label: &str) {
        let some = |xs: Vec<u64>| {
            if xs.is_empty() {
                "-".to_string()
            } else {
                median_u64(xs).to_string()
            }
        };
        let (f, d, c) = (
            median(self.fresh),
            median(self.dynamic),
            median(self.conservative),
        );
        let n = self.scenarios;
        println!(
            "  {:<18} {:>9.2} {:>10.3} {:>9.1} {:>6}/{:<2} {:>10.3} {:>6}/{:<2} {:>9} {:>8} {:>8} {:>9}",
            label,
            ms(f),
            ms(d),
            f.as_secs_f64() / d.as_secs_f64(),
            self.incremental[0],
            n,
            ms(c),
            self.incremental[1],
            n,
            some(self.affected),
            median_u64(self.results),
            some(self.copied),
            median_u64(self.work),
        );
        for (policy, (count, example)) in self.reasons {
            println!(
                "  {:<18}   {policy} rebuilds: {count}, for example: {example}",
                ""
            );
        }
    }
}

fn main() {
    let quick = std::env::args().any(|a| a == "--quick");
    let scenarios = if quick { 3 } else { 5 };
    let (people, orgs) = if quick { (2_000, 10) } else { (20_000, 50) };
    let t = Instant::now();
    let base = Base::new(people, orgs);
    println!(
        "{} triples ({} nodes), loaded in {:.0} ms",
        base.triples.len(),
        base.snapshot.node_count(),
        ms(t.elapsed()),
    );
    for (title, shapes) in [("SHACL Core", SHAPES), ("SPARQL queries", QUERIES)] {
        println!("{title}:");
        let shapes = Shapes::parse(shapes, Format::Turtle, None).unwrap();
        run(&base, &shapes, scenarios);
    }
}

fn run(base: &Base, shapes: &Shapes, scenarios: usize) {
    let mut builds = Vec::new();
    let mut validators = None;
    for _ in 0..3 {
        let t = Instant::now();
        let v = Validator::build_with(&base.snapshot, shapes, UpdatePolicy::Dynamic, None).unwrap();
        builds.push(t.elapsed());
        validators = Some(v);
    }
    let dynamic = validators.unwrap();
    let conservative = dynamic.with_policy(UpdatePolicy::Conservative);
    let validators = [&dynamic, &conservative];
    println!(
        "  {} focus nodes, {} results; fresh validation {:.1} ms (median of 3), work {}",
        dynamic.focus_node_count(),
        dynamic.result_count(),
        ms(median(builds)),
        dynamic.stats().work
    );
    println!(
        "  {:<18} {:>9} {:>10} {:>9} {:>9} {:>10} {:>9} {:>9} {:>8} {:>8} {:>9}",
        "batch",
        "fresh ms",
        "update ms",
        "ratio",
        "inc.",
        "conserv.",
        "inc.",
        "affected",
        "results",
        "copied",
        "work"
    );
    let mut rng = Rng(0x5AC1_1E57);
    let mut fresh = 0;
    for insert in [true, false] {
        for size in [1usize, 10, 100, 1_000, 10_000] {
            if size > base.triples.len() / 8 {
                continue;
            }
            let mut row = Row::new();
            for _ in 0..scenarios {
                let target = base.batch(insert, size, &mut rng, &mut fresh);
                row.measure(&validators, &target, shapes);
            }
            let verb = if insert { "insert" } else { "delete" };
            row.print(&format!("{verb} {size}"));
        }
    }
    let mut row = Row::new();
    for k in 0..scenarios {
        let name = (org(k), ex("name"), string(&format!("Organization {k}")));
        row.measure(&validators, &base.edit(&[], &[name]), shapes);
    }
    row.print("organization name");
    let mut row = Row::new();
    let email = (person(0), ex("email"), string("person0@example.org"));
    row.measure(&validators, &base.edit(&[], &[email]), shapes);
    row.print("person 0's email");
    let mut row = Row::new();
    let axiom = (ex("Employee"), SUBCLASS_OF.to_string(), ex("Person"));
    row.measure(&validators, &base.edit(&[], &[axiom]), shapes);
    row.print("subclass axiom");
}

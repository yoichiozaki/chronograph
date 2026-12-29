//! Run alone on an idle machine: cargo test --locked -p chronograph-core --profile release-tests
//! --lib -- cancel::watch::timing --ignored --nocapture --test-threads=1

use std::cell::Cell;
use std::fmt::Write;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::algorithms::generators::path_graph;
use crate::lp::{LinearProgram, Relation};
use crate::ontology::{Profile, Reasoner};
use crate::rdf::{self, Format};
use crate::shacl::{Shapes, Validator};
use crate::{
    Components, CoreNumbers, Datalog, Dominators, GraphDiff, LocalIndex, MaxFlow, PageRankIndex,
    Rational, ShortestPaths, Snapshot, SpanningForest, StandingQuery, StrongComponents, Triangles,
    Value, cancel, sparql,
};

const N: usize = 200_000;

#[derive(Default)]
struct Gaps(Vec<(&'static str, Duration)>);

impl Gaps {
    fn time<T>(&mut self, name: &'static str, f: impl FnOnce() -> T) -> T {
        let clock = Rc::new(Cell::new((Instant::now(), Duration::ZERO)));
        let record = {
            let clock = clock.clone();
            move || {
                let now = Instant::now();
                let (last, longest) = clock.get();
                if now - last > Duration::from_millis(25) && std::env::var_os("TRACE_GAP").is_some() {
                    eprintln!("{name} {:?} {}", now-last, std::backtrace::Backtrace::force_capture());
                }
                clock.set((now, longest.max(now - last)));
                true
            }
        };
        let out = cancel::run_while(&[], Duration::ZERO, record, || {
            // The first look arms the callback. Include both ends of the call but not
            // the time the caller takes to release the returned value.
            cancel::check();
            clock.set((Instant::now(), Duration::ZERO));
            let result = f();
            cancel::check();
            result
        })
        .unwrap();
        let (_, gap) = clock.get();
        eprintln!("{name}: {gap:?}");
        if gap > Duration::from_millis(50) {
            self.0.push((name, gap));
        }
        out
    }
}

fn graph(g: &mut Gaps) {
    let s = path_graph(N + 1, true).unwrap();
    let bytes = g.time("snapshot export", || s.to_bytes());
    assert_eq!(
        g.time("snapshot load", || Snapshot::from_bytes(&bytes).unwrap())
            .edge_count(),
        N
    );
    g.time("nodes", || s.nodes_with_attrs());
    assert_eq!(g.time("edges", || s.edges_with_attrs()).len(), N);
    let d = GraphDiff {
        added_edges: g.time("weighted edges", || s.edges()),
        ..Default::default()
    };
    let inverse = g.time("inverse", || d.inverse());
    assert!(
        g.time("compose", || d.then(&inverse, true).unwrap())
            .is_empty()
    );
    g.time("shortest paths", || ShortestPaths::build(&s, "0").unwrap());
    g.time("strong components", || StrongComponents::build(&s).unwrap());
    g.time("dominators", || Dominators::build(&s, "0").unwrap());
    g.time("flow", || MaxFlow::build(&s, "0", &N.to_string()).unwrap());
    g.time("PageRank", || PageRankIndex::build(&s, 0.85, 1e-6).unwrap());
    g.time("local", || {
        LocalIndex::build::<crate::Error>(&s, 0, |_, _| Ok(Value::Int(1))).unwrap()
    });
    g.time("Datalog", || {
        Datalog::build(&s, "arc(X,Y) :- edge(X,Y).").unwrap()
    });
    g.time("standing query", || {
        StandingQuery::build(&s, "MATCH (a)-->(b) RETURN a, b", &Default::default()).unwrap()
    });
}

fn undirected(g: &mut Gaps) {
    let s = path_graph(N + 1, false).unwrap();
    g.time("components", || Components::build(&s).unwrap());
    g.time("core numbers", || CoreNumbers::build(&s).unwrap());
    g.time("spanning forest", || SpanningForest::build(&s).unwrap());
    g.time("triangles", || Triangles::build(&s).unwrap());
}

fn program(g: &mut Gaps) {
    let r = |n: i64| Rational::from(n);
    let lp = g.time("linear program", || {
        let mut lp = LinearProgram::minimize();
        for _ in 0..N {
            lp.add_variable(r(1), Some(r(0)), None).unwrap();
        }
        lp.add_constraint((0..N).map(|j| (j, r(1))), Relation::LessEqual, r(1))
            .unwrap();
        lp
    });
    let solution = g.time("solve", || lp.solve().unwrap());
    g.time("verify", || solution.verify(&lp).unwrap());
}

fn triples(g: &mut Gaps) {
    let mut text = String::new();
    for i in 0..N {
        writeln!(text, "<urn:s{i}> <urn:p> <urn:o> .").unwrap();
    }
    let s = g.time("RDF import", || {
        rdf::parse(&text, Format::NTriples, &Default::default(), "data").unwrap()
    });
    g.time("RDF export", || {
        rdf::serialize(&s, Format::NTriples, &Default::default()).unwrap()
    });
    let query = "SELECT ?s WHERE { ?s <urn:p> <urn:o> }";
    g.time("standing SPARQL", || {
        sparql::StandingQuery::build(&s, query, &Default::default()).unwrap()
    });
    let result = sparql::query(&s, query, &Default::default()).unwrap();
    g.time("CSV", || result.to_csv().unwrap());
    g.time("TSV", || result.to_tsv().unwrap());
    g.time("JSON", || result.to_json().unwrap());
    g.time("XML", || result.to_xml().unwrap());
    g.time("RDFS", || Reasoner::build(&s, Profile::Rdfs).unwrap());
    let shapes = Shapes::parse(
        "PREFIX sh: <http://www.w3.org/ns/shacl#>
         <urn:shape> sh:targetSubjectsOf <urn:p> ; sh:nodeKind sh:IRI .",
        Format::Turtle,
        None,
    )
    .unwrap();
    g.time("SHACL", || Validator::build(&s, &shapes).unwrap());
}

#[test]
#[ignore = "wall clock; run alone with --profile release-tests"]
fn longest_gap_between_token_checks() {
    if cfg!(debug_assertions) {
        panic!("use --profile release-tests");
    }
    let mut gaps = Gaps::default();
    program(&mut gaps);
    graph(&mut gaps);
    undirected(&mut gaps);
    triples(&mut gaps);
    assert!(gaps.0.is_empty(), "gaps above 50 ms: {:?}", gaps.0);
}

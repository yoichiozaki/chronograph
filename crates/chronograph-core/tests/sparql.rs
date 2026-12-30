//! SPARQL over snapshots: the properties Chronograph adds to the W3C suite (determinism across
//! histories, annotations, named graphs as edge keys, options and errors), and updates checked
//! against an independent model: the expected dataset, computed quad by quad and loaded
//! through the RDF mapping, must have the same content digest as the updated workspace.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chronograph_core::rdf::{self, Format, ParseOptions, Quad, Term, Triple};
use chronograph_core::sparql::{
    self, Document, Loader, Query, QueryOptions, QueryResult, ResultsFormat, Service, Update,
    UpdateOptions,
};
use chronograph_core::{
    Error, Graph, Nodes, PlanStep, QueryPlan, Snapshot, Value, diff, merge_with,
};
use common::{ONE_IN, small_stack};

const EX: &str = "http://example.org/";

fn parse(doc: &str, format: Format) -> Snapshot {
    rdf::parse(doc, format, &ParseOptions::default(), "test").unwrap()
}

fn select(s: &Snapshot, q: &str) -> Vec<Vec<String>> {
    let r = sparql::query(s, q, &QueryOptions::default()).unwrap_or_else(|e| panic!("{q}: {e}"));
    r.solutions()
        .unwrap()
        .rows()
        .iter()
        .map(|row| {
            row.iter()
                .map(|t| t.as_ref().map_or("-".into(), Term::to_string))
                .collect()
        })
        .collect()
}

const DOC: &str = r#"
PREFIX : <http://example.org/>
PREFIX attr: <https://yoichiozaki.github.io/chronograph/attr#>
:flu a :Disease ; :label "Influenza"@en ; :causedBy :virus {| attr:source "ICD-11" ; :rank 2 |} .
:cold a :Disease ; :label "Cold"@en ; :causedBy :rhino .
:virus :partOf :orthomyxo . :orthomyxo :partOf :virus2 .
:flu :symptom [ :label "fever" ] , [ :label "cough" ] .
"#;

#[test]
fn results_depend_only_on_content() {
    let a = parse(DOC, Format::Turtle);
    // The same content reached through another history: other handles, other node order.
    let mut g = Graph::new_multi(true);
    rdf::load_into(
        &mut g,
        "<http://example.org/zzz> <http://example.org/p> <http://example.org/aaa> .\n\
         <http://example.org/virus> <http://example.org/x> \"1\" .",
        Format::NTriples,
        &ParseOptions::default(),
    )
    .unwrap();
    g.commit("other");
    rdf::load_into(&mut g, DOC, Format::Turtle, &ParseOptions::default()).unwrap();
    let b = g.commit("same content");
    assert_eq!(a.content_digest(), b.content_digest());
    for q in [
        "SELECT * { ?s ?p ?o }",
        "SELECT ?s ?o { ?s <http://example.org/partOf>* ?o }",
        "SELECT ?x (COUNT(*) AS ?n) { ?x ?p ?o } GROUP BY ?x",
        "SELECT DISTINCT ?p { ?s ?p ?o OPTIONAL { ?o ?q ?r } }",
        "SELECT ?l { ?d a <http://example.org/Disease> ; <http://example.org/label> ?l }",
    ] {
        assert_eq!(select(&a, q), select(&b, q), "{q}");
    }
}

#[test]
fn the_order_of_solutions_does_not_depend_on_earlier_queries() {
    // The first query on a snapshot has no index yet. Joining from the rarer predicate gives
    // another order than joining from the first one.
    let doc = "PREFIX : <http://example.org/>
        :a :p :z . :b :p :y . :c :p :x . :z :q 1 . :y :q 1 .
        :g { :a :p :z . :b :p :y . :c :p :x . :z :q 1 . :y :q 1 }
        :h { :d :p :w . :w :q 1 . :a :p :y }";
    let annotated = "PREFIX : <http://example.org/>
        :a :p :z {| :since 1 ; :by :m |} . :b :p :y {| :since 1 ; :by :m |} . :c :p :x {| :since 1 |} .";
    let join = "?x :p ?o . ?o :q ?v";
    let annotations =
        "?r :since ?v . ?r :by ?w . ?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> ?x";
    for (doc, format, query) in [
        (doc, Format::TriG, format!("SELECT ?x {{ {join} }} LIMIT 1")),
        (doc, Format::TriG, format!("SELECT ?x ?o {{ {join} }}")),
        (
            doc,
            Format::TriG,
            format!("SELECT (SAMPLE(?x) AS ?s) (GROUP_CONCAT(STR(?x)) AS ?all) {{ {join} }}"),
        ),
        (
            doc,
            Format::TriG,
            format!("SELECT ?x {{ {join} }} ORDER BY ?v"),
        ),
        (
            doc,
            Format::TriG,
            format!("SELECT * {{ ?s :q ?v OPTIONAL {{ {join} }} }}"),
        ),
        (
            doc,
            Format::TriG,
            format!("SELECT ?g ?x {{ GRAPH ?g {{ {join} }} }}"),
        ),
        (
            doc,
            Format::TriG,
            format!("SELECT ?x FROM :g FROM :h {{ {join} }}"),
        ),
        (
            annotated,
            Format::Turtle,
            format!("SELECT ?x {{ {annotations} }}"),
        ),
    ] {
        let query = format!("PREFIX : <http://example.org/> {query}");
        let cold = select(&parse(doc, format), &query);
        assert!(!cold.is_empty(), "{query}");
        let s = parse(doc, format);
        std::thread::scope(|scope| {
            let queries: Vec<_> = (0..4).map(|_| scope.spawn(|| select(&s, &query))).collect();
            for q in queries {
                assert_eq!(q.join().unwrap(), cold, "{query}, four at once");
            }
        });
        assert_eq!(select(&s, &query), cold, "{query}, again");
        let warm = parse(doc, format);
        select(&warm, "SELECT * { GRAPH ?g { ?s ?p ?o } ?s ?p ?o }");
        assert_eq!(select(&warm, &query), cold, "{query}, after another one");
    }
}

#[test]
fn annotations_are_queried_as_their_reifier_triples() {
    let s = parse(DOC, Format::Turtle);
    let rows = select(
        &s,
        "PREFIX : <http://example.org/> PREFIX attr: <https://yoichiozaki.github.io/chronograph/attr#> \
         SELECT ?r ?t ?src ?rank { ?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> ?t ; \
         attr:source ?src ; :rank ?rank }",
    );
    assert_eq!(rows.len(), 1);
    let (r, t) = (&rows[0][0], &rows[0][1]);
    assert_eq!(
        t,
        "<<( <http://example.org/flu> <http://example.org/causedBy> <http://example.org/virus> )>>"
    );
    assert_eq!(rows[0][2], "\"ICD-11\"");
    assert_eq!(
        rows[0][3],
        "\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>"
    );
    // The reifier is the blank node rdf::serialize writes for the annotation.
    let nt = rdf::serialize(&s, Format::NTriples, &Default::default()).unwrap();
    assert!(nt.contains(&format!(
        "{r} <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies>"
    )));
    // Every triple of the dataset the snapshot holds, and nothing else.
    let all = sparql::query(&s, "CONSTRUCT WHERE { ?s ?p ?o }", &QueryOptions::default()).unwrap();
    let expected = rdf::to_dataset(&s).unwrap();
    assert!(
        all.to_dataset()
            .unwrap()
            .is_isomorphic(&expected, &Default::default())
            .unwrap()
    );
}

#[test]
fn generated_blank_nodes_are_new() {
    // Blank nodes that are no nodes of the snapshot, with the labels that queries, updates and
    // annotations give to new ones.
    let a = "<http://example.org/a>";
    let p = "<http://example.org/p>";
    let annotated = parse(&format!("{a} {p} {a} {{| {p} 1 |}} ."), Format::Turtle);
    let nq = rdf::serialize(&annotated, Format::NTriples, &Default::default()).unwrap();
    let reifier = nq
        .lines()
        .find(|l| l.contains(reifies()))
        .map(|l| l[2..].split(' ').next().unwrap())
        .unwrap();
    for label in ["sparql1", "u1", reifier] {
        let hidden = format!("<<( {a} {p} _:{label} )>>");
        let mut g = annotated.branch();
        g.add_node(&hidden).unwrap();
        let plain = || Vec::<(&str, Value)>::new();
        let (id, key) = (&a[1..a.len() - 1], &p[1..p.len() - 1]);
        g.add_parallel_edge(id, &hidden, Some(key), 1, plain())
            .unwrap();
        let named = format!("{key} _:{label}");
        g.add_parallel_edge(id, id, Some(&named), 1, plain())
            .unwrap();
        let s = g.commit("hidden labels");
        let quads = rdf::to_dataset(&s).unwrap();
        // The reifier is new.
        let q = format!("SELECT ?r {{ ?r {} ?t }}", reifies());
        let rows = select(&s, &q);
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0][0], format!("_:{label}"));
        assert!(quads.to_nquads().contains(&format!("{} ", rows[0][0])));
        // So are the blank nodes of expressions, also when the graph name comes later.
        let rows = select(
            &s,
            "SELECT ?b ?g { BIND(BNODE() AS ?b) GRAPH ?g { ?s ?p ?o } }",
        );
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0][0], rows[0][1]);
        // And those of templates.
        let r = sparql::query(
            &s,
            &format!("CONSTRUCT {{ [] {p} ?t }} WHERE {{ {a} {p} ?t FILTER(!ISIRI(?t)) }}"),
            &QueryOptions::default(),
        )
        .unwrap();
        let expected = format!("_:new {p} <<( {a} {p} _:old )>> .");
        let expected = rdf::parse_dataset(&expected, Format::NQuads, None).unwrap();
        let got = r.to_dataset().unwrap();
        assert!(got.is_isomorphic(&expected, &Default::default()).unwrap());
        for update in [
            format!("INSERT DATA {{ [] {p} 2 }}"),
            format!("INSERT {{ [] {p} 2 }} WHERE {{ {a} {p} {a} }}"),
        ] {
            let mut g = s.branch();
            sparql::update(&mut g, &update, &UpdateOptions::default()).unwrap();
            let two = "\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>";
            let expected = format!("{}_:new {p} {two} .\n", quads.to_nquads());
            let expected = rdf::parse_dataset(&expected, Format::NQuads, None).unwrap();
            let got = rdf::to_dataset(&g.commit("inserted")).unwrap();
            assert!(
                got.is_isomorphic(&expected, &Default::default()).unwrap(),
                "{update}: {}",
                got.to_nquads()
            );
        }
    }
}

#[test]
fn new_blank_nodes_are_none_of_those_in_parameters() {
    // A blank node is in two graphs, so their merge has two, which get new labels.
    let s = parse(
        "PREFIX : <urn:> :g { _:b :p :o } :h { _:b :p :q }",
        Format::TriG,
    );
    let shared = select(&s, "SELECT ?s { GRAPH ?g { ?s ?p <urn:o> } }")[0][0].clone();
    // The labels that the engine gives to new blank nodes, at any depth of a parameter.
    let labels = [
        "_:sparql1".into(),
        "_:sparql2".into(),
        format!("{shared}-1"),
        format!("{shared}-2"),
    ];
    let depths = [
        "@",
        "<<( @ <urn:p> <urn:o> )>>",
        "<<( <urn:s> <urn:p> @ )>>",
        "<<( @ <urn:p> <<( <urn:s> <urn:p> @ )>> )>>",
        "<<( _:other <urn:p> <<( <urn:s> <urn:p> <<( <urn:s> <urn:p> @ )>> )>> )>>",
    ];
    for (label, depth) in labels
        .iter()
        .flat_map(|label| depths.map(|depth| (label, depth)))
    {
        let t = depth.replace('@', label);
        let options = QueryOptions {
            bindings: vec![("t".into(), Term::from_node_id(&t).unwrap())],
            ..QueryOptions::default()
        };
        let run = |q: &str| sparql::query(&s, q, &options).unwrap_or_else(|e| panic!("{e}: {q}"));
        // Whether something has looked into the parameter before does not matter.
        for look in [
            "",
            "BIND(SUBJECT(?t) AS ?inside)",
            "BIND(OBJECT(OBJECT(?t)) AS ?inside)",
        ] {
            let q =
                format!("CONSTRUCT {{ [] <urn:says> ?t }} WHERE {{ VALUES ?i {{ 1 2 }} {look} }}");
            let expected = format!("_:new1 <urn:says> {t} .\n_:new2 <urn:says> {t} .\n");
            let expected = rdf::parse_dataset(&expected, Format::NQuads, None).unwrap();
            let got = run(&q).to_dataset().unwrap();
            assert!(
                got.is_isomorphic(&expected, &Default::default()).unwrap(),
                "{q}, {t}: {}",
                got.to_nquads()
            );
            for new in ["BNODE()", "BNODE(\"x\")"] {
                let q = format!("SELECT (BNODE() AS ?a) ({new} AS ?b) {{ {look} }}");
                for row in rows_of(run(&q)) {
                    let new: BTreeSet<_> = row.iter().flatten().collect();
                    assert!(new.len() == 2 && !new.contains(label), "{q}, {t}: {row:?}");
                }
            }
        }
        let q = "SELECT ?s FROM <urn:g> FROM <urn:h> { ?s <urn:p> ?o }";
        let merged = rows_of(run(q)).concat();
        let merged: BTreeSet<_> = merged.iter().flatten().collect();
        assert!(
            merged.len() == 2 && !merged.contains(label),
            "{t}: {merged:?}"
        );
    }
}

#[test]
fn named_graphs_are_edge_keys() {
    let s = parse(
        "PREFIX : <http://example.org/>
         :a :p :b .
         :g1 { :a :p :c . :c :q :d }
         :g2 { :a :p :c . :x :q :y }",
        Format::TriG,
    );
    assert_eq!(
        select(&s, "SELECT ?o { ?s ?p ?o }"),
        [["<http://example.org/b>"]]
    );
    assert_eq!(
        select(
            &s,
            "SELECT ?g (COUNT(*) AS ?n) { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g ORDER BY ?g"
        ),
        [
            [
                "<http://example.org/g1>",
                "\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>"
            ],
            [
                "<http://example.org/g2>",
                "\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>"
            ]
        ]
    );
    // FROM merges graphs: the triple in both is one triple of the default graph.
    let merged = select(
        &s,
        "SELECT ?s ?o FROM <http://example.org/g1> FROM <http://example.org/g2> { ?s <http://example.org/p> ?o }",
    );
    assert_eq!(
        merged,
        [["<http://example.org/a>", "<http://example.org/c>"]]
    );
    // FROM NAMED restricts GRAPH; without FROM the default graph is then empty.
    assert_eq!(
        select(
            &s,
            "SELECT ?g ?s { GRAPH ?g { ?s <http://example.org/q> ?o } } ORDER BY ?s"
        )
        .len(),
        2
    );
    assert_eq!(
        select(
            &s,
            "SELECT ?g ?s FROM NAMED <http://example.org/g2> { GRAPH ?g { ?s <http://example.org/q> ?o } }"
        ),
        [["<http://example.org/g2>", "<http://example.org/x>"]]
    );
    assert!(
        select(
            &s,
            "SELECT * FROM NAMED <http://example.org/g2> { ?s ?p ?o }"
        )
        .is_empty()
    );
}

#[test]
fn a_dataset_has_each_graph_once_in_name_order() {
    let doc = "PREFIX : <http://example.org/> :g { :s :p :v } :b { :s :p :v . :t :p :v }";
    let s = parse(doc, Format::TriG);
    let ask = |q: &str| select(&s, &format!("PREFIX : <http://example.org/> {q}"));
    let name = |n: &str| format!("<{EX}{n}>");
    let named = "FROM NAMED :g FROM NAMED :none FROM NAMED :b FROM NAMED :g";
    assert_eq!(
        ask(&format!("SELECT ?g {named} {{ GRAPH ?g {{}} }}")),
        [[name("b")], [name("g")]]
    );
    assert_eq!(
        ask(&format!(
            "SELECT ?g ?s {named} {{ GRAPH ?g {{ ?s :p :v }} }}"
        )),
        [
            [name("b"), name("s")],
            [name("b"), name("t")],
            [name("g"), name("s")]
        ]
    );
    // How many solutions a graph gives for the empty pattern: none if the dataset lacks it.
    for (clause, graph, solutions) in [
        ("", ":g", 1),
        ("", ":none", 0),
        (named, ":g", 1),
        (named, ":none", 0),
        ("FROM NAMED :g", ":b", 0),
        ("FROM :g", ":g", 0),
    ] {
        let q = format!("SELECT ?x {clause} {{ GRAPH {graph} {{}} }}");
        assert_eq!(ask(&q).len(), solutions, "{q}");
    }
    assert_eq!(ask("SELECT ?s FROM :g FROM :g { ?s :p :v }").len(), 1);
    assert_eq!(ask("SELECT ?s FROM :none { ?s :p :v }").len(), 0);
    // The clauses of an update are the same: a template has one blank node per solution.
    let update = |clause: &str, pattern: &str| {
        let mut g = s.branch();
        let text = format!(
            "PREFIX : <http://example.org/> INSERT {{ [] :event ?s }} {clause} WHERE {{ {pattern} }}"
        );
        let stats = sparql::update(&mut g, &text, &UpdateOptions::default()).unwrap();
        (stats.inserted, g.commit("").content_digest())
    };
    for (once, more, pattern) in [
        (
            "USING NAMED :g",
            "USING NAMED :g USING NAMED :none USING NAMED :g",
            "GRAPH ?g { ?s :p :v }",
        ),
        ("USING :g", "USING :g USING :g", "?s :p :v"),
        ("USING :g", "USING :none USING :g", "?s :p :v"),
    ] {
        assert_eq!(update(once, pattern).0, 1, "{once}");
        assert_eq!(update(once, pattern), update(more, pattern), "{more}");
    }
}

#[test]
fn a_merge_does_not_share_blank_nodes() {
    let prologue = "PREFIX : <http://example.org/> ";
    let s = parse(
        "PREFIX : <http://example.org/>
         :g { _:a :p :x . _:a :knows _:b . _:b :p :b . :s :p :x }
         :h { _:a :q :y . _:c :p :b . :s :p :x }",
        Format::TriG,
    );
    let ask = |q: &str| {
        let r = sparql::query(&s, &format!("{prologue}{q}"), &QueryOptions::default());
        r.unwrap_or_else(|e| panic!("{q}: {e}")).boolean().unwrap()
    };
    let rows = |q: &str| select(&s, &format!("{prologue}{q}"));
    // The node that both graphs have becomes two, but not within one graph or in the dataset.
    assert!(!ask("ASK FROM :g FROM :h { ?a :p :x ; :q :y }"));
    assert!(ask("ASK { GRAPH :g { ?a :p :x } GRAPH :h { ?a :q :y } }"));
    assert!(ask(
        "ASK FROM NAMED :g FROM NAMED :h { GRAPH :g { ?a :p :x } GRAPH :h { ?a :q :y } }"
    ));
    assert!(ask(
        "ASK FROM :g FROM :h { ?a :p :x ; :knows ?b . ?b :p :b }"
    ));
    assert!(ask("ASK FROM :g FROM :h { ?a :p :x ; :knows/:p :b }"));
    // Nor does the merge share it with a named graph; one graph is not a merge.
    assert!(!ask(
        "ASK FROM :g FROM :h FROM NAMED :g { ?a :knows ?b GRAPH :g { ?a :knows ?b } }"
    ));
    assert!(ask(
        "ASK FROM :g FROM NAMED :g { ?a :knows ?b GRAPH :g { ?a :knows ?b } }"
    ));
    // Ground triples are the same in every graph; other blank nodes keep their labels.
    assert_eq!(
        rows("SELECT ?s FROM :g FROM :h { ?s :p :x FILTER(isIRI(?s)) }").len(),
        1
    );
    assert_eq!(rows("SELECT * FROM :g FROM :h { ?s ?p ?o }").len(), 6);
    assert_eq!(
        rows("SELECT ?b FROM :g FROM :h { ?a :knows ?b }"),
        rows("SELECT ?b { GRAPH :g { ?a :knows ?b } }")
    );
    let shared = rows("SELECT ?a { GRAPH :g { ?a :knows ?b } }");
    let renamed = rows("SELECT ?a FROM :h FROM :g { { ?a :knows ?b } UNION { ?a :q :y } }");
    let label = &shared[0][0];
    assert_eq!(renamed, [[format!("{label}-1")], [format!("{label}-2")]]);
    let described = format!("{prologue}DESCRIBE ?a FROM :g FROM :h {{ ?a :q :y }}");
    let described = sparql::query(&s, &described, &QueryOptions::default()).unwrap();
    assert_eq!(described.triples().unwrap().len(), 1);
    // USING describes the same dataset, so nothing is inserted.
    let mut g = s.branch();
    let claim = |using: &str| {
        format!("{prologue}INSERT {{ :claim :p :y }} {using} WHERE {{ ?a :p :x ; :q :y }}")
    };
    let stats = sparql::update(
        &mut g,
        &claim("USING :g USING :h"),
        &UpdateOptions::default(),
    );
    assert_eq!(stats.unwrap().inserted, 0);
}

#[test]
fn from_equals_the_merge_written_out() {
    const REIFIES: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies>";
    let iri = |n: &str| format!("<{EX}{n}>");
    let run = |s: &Snapshot, clause: &str, pattern: &str| {
        // One blank node per solution makes the solutions a graph, whose isomorphism is that of
        // the multisets. The names of the blank nodes make it easy to find.
        let q = format!(
            "PREFIX : <{EX}> PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
             CONSTRUCT {{ [] a :Solution ; :x ?x, ?m ; :y ?y, ?n ; :z ?z, ?o }} {clause}
             WHERE {{ {pattern} OPTIONAL {{ ?x :name ?m }} OPTIONAL {{ ?y :name ?n }}
                      OPTIONAL {{ ?z :name ?o }} }}"
        );
        let r = sparql::query(s, &q, &QueryOptions::default());
        r.unwrap_or_else(|e| panic!("{q}: {e}"))
            .to_dataset()
            .unwrap()
    };
    let patterns = [
        "?x :p ?y",
        "?x ?y ?z",
        "?x :p ?y . ?x :q ?z",
        "?x :p ?y . ?y :q ?z",
        "?x :p ?y . ?z :p ?y",
        "?x :p+ ?y",
        "?x (:p|^:q)* ?y",
        "?x !(:p|:name) ?y",
        "?x :p ?y OPTIONAL { ?y :q ?z }",
        "?x :p ?y FILTER EXISTS { ?y :q ?x }",
        "?x :p ?y MINUS { ?x :q ?z }",
        "?x rdf:reifies ?y OPTIONAL { ?x :since ?z }",
        "?x rdf:reifies ?y . ?z rdf:reifies ?y",
        // Triple terms that the pattern takes apart, and those that it puts together.
        "?x rdf:reifies <<( ?y ?w ?z )>>",
        "?x rdf:reifies <<( ?y ?w ?z )>> . ?y :p ?v",
        "?x :p ?y . ?z rdf:reifies <<( ?x :p ?y )>>",
        "?x ?w ?y ~ ?z {| :since ?v |}",
        "?x :q ?y . << ?y ?w ?z >> :since ?v",
        "?x :p ?y FILTER NOT EXISTS { ?x :p ?y ~ [] }",
        "?x ?w ?y BIND(TRIPLE(?x, ?w, ?y) AS ?t) ?z rdf:reifies ?t",
        "?z rdf:reifies ?t BIND(SUBJECT(?t) AS ?x) ?x :q ?y",
        "GRAPH ?z { ?x :p ?y }",
        "?x :p ?y GRAPH ?z { ?x ?w ?y }",
        "?x :p ?y GRAPH :k { ?y :q ?z }",
    ];
    let mut rng = Rng(322);
    let mut found = 0;
    for round in 0..40 {
        let mut lines = BTreeSet::new();
        for i in 0..12 {
            let (a, b) = (iri("a"), iri("b"));
            let ends = ["_:a", "_:b", "_:c", &a, &b];
            let (from, to) = (rng.pick(&ends), rng.pick(&ends));
            let predicate = iri(rng.pick(&["p", "q"]));
            let name = rng.pick(&["g", "h", "k"]);
            let graph = iri(name);
            lines.insert(format!("{from} {predicate} {to} {graph} .\n"));
            for blank in [from, to].into_iter().filter(|t| t.starts_with("_:")) {
                lines.insert(format!(
                    "{blank} {} \"{} {name}\" {graph} .\n",
                    iri("name"),
                    &blank[2..]
                ));
            }
            if i % 4 == 0 {
                // An annotation, or a reifier of a triple that the graph may not have.
                let of = rng.pick(&[to, from]);
                lines.insert(format!(
                    "_:r{i} {REIFIES} <<( {from} {predicate} {of} )>> {graph} .\n"
                ));
                lines.insert(format!("_:r{i} {} \"{i}\" {graph} .\n", iri("since")));
            }
        }
        let doc: String = lines.into_iter().collect();
        let s = parse(&doc, Format::NQuads);
        for (clause, named) in [
            ("FROM :g FROM :h", &[][..]),
            ("FROM :h FROM :g FROM NAMED :g FROM NAMED :k", &["g", "k"]),
        ] {
            let mut written = String::new();
            for line in nquads(&s) {
                for graph in ["g", "h"] {
                    if let Some(triple) = line.strip_suffix(&format!(" {} .\n", iri(graph))) {
                        written += &format!("{} .\n", triple.replace("_:", &format!("_:{graph}")));
                    }
                }
                if named
                    .iter()
                    .any(|g| line.ends_with(&format!(" {} .\n", iri(g))))
                {
                    written += &line;
                }
            }
            let written = parse(&written, Format::NQuads);
            for pattern in patterns {
                let (ours, expected) = (run(&s, clause, pattern), run(&written, "", pattern));
                assert!(
                    ours.is_isomorphic(&expected, &Default::default()).unwrap(),
                    "round {round}: {pattern} {clause}\n{doc}"
                );
                found += usize::from(!expected.is_empty());
            }
        }
    }
    assert!(found > 1_000, "{found}");
}

// ----- triple terms (SPARQL 1.2) -----

/// A part of a pattern: a variable (one that begins with `_:` is a blank node of the query), a
/// term or a triple term.
#[derive(Clone, Debug)]
enum Part {
    Var(String),
    Term(Term),
    Triple(Box<[Part; 3]>),
}

type Binding = BTreeMap<String, Term>;

impl Part {
    fn text(&self) -> String {
        match self {
            Part::Var(v) if v.starts_with("_:") => v.clone(),
            Part::Var(v) => format!("?{v}"),
            Part::Term(t) => t.to_string(),
            Part::Triple(t) => {
                let [s, p, o] = t.each_ref().map(Part::text);
                format!("<<( {s} {p} {o} )>>")
            }
        }
    }

    /// Whether this is `t` for some values of the variables without one in `row`, which get them.
    fn unify(&self, t: &Term, row: &mut Binding) -> bool {
        match (self, t) {
            (Part::Var(v), t) => row.entry(v.clone()).or_insert_with(|| t.clone()) == t,
            (Part::Term(x), t) => x == t,
            (Part::Triple(of), Term::Triple(t)) => {
                let terms = [
                    t.subject().clone(),
                    t.predicate().clone().into(),
                    t.object().clone(),
                ];
                of.iter().zip(&terms).all(|(p, t)| p.unify(t, row))
            }
            (Part::Triple(_), _) => false,
        }
    }

    /// `t` itself, or something that it matches. A variable stands for one of the terms in `of`
    /// where possible, so that most patterns have a solution.
    fn of(rng: &mut Rng, t: &Term, of: &mut Vec<Term>) -> Part {
        let names = ["a", "b", "c", "d", "e", "f", "_:x", "_:y"];
        match t {
            Term::Triple(t) if rng.below(4) > 0 => {
                Part::Triple(Box::new(Part::of_triple(rng, t, of)))
            }
            Term::Iri(_) | Term::Literal(_) if rng.below(2) == 0 => Part::Term(t.clone()),
            _ if rng.below(8) == 0 => Part::Var(rng.pick(&names).into()),
            _ => {
                let i = of.iter().position(|x| x == t).unwrap_or(of.len());
                if i == of.len() {
                    of.push(t.clone());
                }
                Part::Var(names[i % names.len()].into())
            }
        }
    }

    fn of_triple(rng: &mut Rng, t: &Triple, of: &mut Vec<Term>) -> [Part; 3] {
        let subject = Part::of(rng, t.subject(), of);
        let predicate = Part::of_predicate(rng, t.predicate());
        [subject, predicate, Part::of(rng, t.object(), of)]
    }

    /// (No blank node stands for a predicate.)
    fn of_predicate(rng: &mut Rng, p: &rdf::Iri) -> Part {
        if rng.below(2) == 0 {
            Part::Term(p.clone().into())
        } else {
            Part::Var(rng.pick(&["a", "p", "q", "r"]).into())
        }
    }
}

/// The solutions of triple patterns in `triples` that extend `row`, by trying every triple for
/// every pattern.
fn search(patterns: &[[Part; 3]], triples: &[Triple], row: &Binding, out: &mut Vec<Binding>) {
    let Some(([s, p, o], rest)) = patterns.split_first() else {
        out.push(row.clone());
        return;
    };
    for t in triples {
        let mut row = row.clone();
        if s.unify(t.subject(), &mut row)
            && p.unify(&t.predicate().clone().into(), &mut row)
            && o.unify(t.object(), &mut row)
        {
            search(rest, triples, &row, out);
        }
    }
}

/// Triples with triple terms in triple terms, reifiers of asserted and of other triples, and
/// annotations, in two graphs.
fn triples_about_triples(rng: &mut Rng) -> String {
    fn object(rng: &mut Rng, depth: usize) -> String {
        if depth > 0 && rng.below(3) == 0 {
            return format!("<<( {} )>>", triple(rng, depth - 1));
        }
        let simple = ["<urn:a>", "<urn:b>", "_:x", "\"1\"", "\"x\"@en--ltr"];
        rng.pick(&simple).into()
    }
    fn triple(rng: &mut Rng, depth: usize) -> String {
        let subject = rng.pick(&["<urn:a>", "<urn:b>", "_:x", "_:y"]);
        let predicate = rng.pick(&["<urn:p>", "<urn:q>"]);
        format!("{subject} {predicate} {}", object(rng, depth))
    }
    let mut doc = String::new();
    for i in 0..10 {
        let g = rng.pick(&["", "", "<urn:g>"]);
        let t = triple(rng, 2);
        if rng.below(3) > 0 {
            doc += &format!("{t} {g} .\n");
        }
        if rng.below(2) == 0 {
            let r = [format!("_:r{i}"), "_:s".into(), "<urn:r>".into()][rng.below(3)].clone();
            doc += &format!("{r} {REIFIES} <<( {t} )>> {g} .\n");
            for _ in 0..rng.below(3) {
                let p = rng.pick(&["<urn:p>", "<urn:since>"]);
                doc += &format!("{r} {p} {} {g} .\n", object(rng, 1));
            }
        }
    }
    doc
}

/// Statements that some of `triples` match, each in one of the ways to write it, and the triple
/// patterns that they stand for.
fn random_statements(rng: &mut Rng, triples: &[Triple]) -> (String, Vec<[Part; 3]>) {
    let reifies = Part::Term(Term::iri(rdf::RDF_REIFIES).unwrap());
    let (mut text, mut patterns) = (String::new(), Vec::new());
    let mut terms = Vec::new();
    for i in 0..1 + rng.below(3) {
        let t = &triples[rng.below(triples.len())];
        let way = rng.below(5);
        let reified = match t.object() {
            Term::Triple(of) if t.predicate().as_str() == rdf::RDF_REIFIES && way > 0 => of,
            _ => {
                let of = Part::of_triple(rng, t, &mut terms);
                let [s, p, o] = of.each_ref().map(Part::text);
                text += &format!("{s} {p} {o} . ");
                patterns.push(of);
                continue;
            }
        };
        let of = Part::of_triple(rng, reified, &mut terms);
        let [s, p, o] = of.each_ref().map(Part::text);
        // A reifier without a name is a blank node of the query.
        let named = rng.below(2) == 0;
        let (r, name) = if named {
            let r = Part::of(rng, t.subject(), &mut terms);
            let name = format!("~ {}", r.text());
            (r, name)
        } else {
            (Part::Var(format!("_:r{i}")), String::new())
        };
        let others = triples
            .iter()
            .filter(|x| x.subject() == t.subject() && *x != t);
        let others: Vec<&Triple> = others.collect();
        let about = (!others.is_empty()).then(|| {
            let x = others[rng.below(others.len())];
            [
                Part::of_predicate(rng, x.predicate()),
                Part::of(rng, x.object(), &mut terms),
            ]
        });
        let more = about
            .as_ref()
            .map(|[p, o]| format!("{} {}", p.text(), o.text()));
        patterns.push([
            r.clone(),
            reifies.clone(),
            Part::Triple(Box::new(of.clone())),
        ]);
        patterns.extend(about.map(|[p, o]| [r, p, o]));
        if way < 3 {
            let more = more.unwrap_or_default();
            text += &format!("<< {s} {p} {o} {name} >> {more} . ");
        } else {
            patterns.push(of);
            text += &match more {
                Some(more) => format!("{s} {p} {o} {name} {{| {more} |}} . "),
                None if named => format!("{s} {p} {o} {name} . "),
                None => format!("{s} {p} {o} ~ . "),
            };
        }
    }
    (text, patterns)
}

#[test]
fn patterns_match_triple_terms_like_a_search_through_all_triples() {
    let mut rng = Rng(450);
    let (mut queries, mut found) = (0, 0);
    for round in 0..700 {
        let doc = triples_about_triples(&mut rng);
        let s = parse(&doc, Format::NQuads);
        let graph = ["", "", "<urn:g>"][rng.below(3)];
        let name = (!graph.is_empty()).then(|| Term::iri("urn:g").unwrap());
        let dataset = rdf::to_dataset(&s).unwrap().into_quads();
        let quads = dataset.into_iter().filter(|q| q.graph() == name.as_ref());
        let triples = quads.map(|q| {
            let (s, p, o) = (q.subject(), q.predicate(), q.object());
            Triple::new(s.clone(), p.clone(), o.clone()).unwrap()
        });
        let triples: Vec<Triple> = triples.collect();
        if triples.is_empty() {
            continue;
        }
        let (mut text, patterns) = random_statements(&mut rng, &triples);
        if !graph.is_empty() {
            text = format!("GRAPH {graph} {{ {text} }}");
        }
        // Values for two of the variables: terms that a query can name.
        let terms = triples.iter().map(|t| t.object());
        let terms: Vec<&Term> = terms.filter(|t| !t.to_string().contains("_:")).collect();
        let values: Vec<Binding> = (0..3)
            .map(|_| {
                let mut row = Binding::new();
                for v in ["a", "b"] {
                    if !terms.is_empty() && rng.below(3) > 0 {
                        row.insert(v.into(), terms[rng.below(terms.len())].clone());
                    }
                }
                row
            })
            .collect();
        let cell = |row: &Binding, v: &str| row.get(v).map_or("UNDEF".into(), Term::to_string);
        let rows = values
            .iter()
            .map(|r| format!("({} {}) ", cell(r, "a"), cell(r, "b")));
        let rows = format!("VALUES (?a ?b) {{ {}}}", rows.collect::<String>());

        for (query, optional, exists) in [
            (text.clone(), false, false),
            (format!("{rows} OPTIONAL {{ {text} }}"), true, false),
            (format!("{rows} FILTER EXISTS {{ {text} }}"), false, true),
        ] {
            let starts = if optional || exists {
                values.clone()
            } else {
                vec![Binding::new()]
            };
            let mut expected = Vec::new();
            for start in starts {
                let mut matches = Vec::new();
                search(&patterns, &triples, &start, &mut matches);
                if exists && !matches.is_empty() || optional && matches.is_empty() {
                    matches = vec![start];
                }
                expected.extend(matches);
            }
            for row in &mut expected {
                row.retain(|v, _| !v.starts_with("_:"));
            }
            expected.sort();
            let query = format!("SELECT * {{ {query} }}");
            let r = sparql::query(&s, &query, &QueryOptions::default());
            let r = r.unwrap_or_else(|e| panic!("{query}: {e}"));
            let r = r.solutions().unwrap();
            let solution = |row: &Vec<Option<Term>>| -> Binding {
                let cells = r.variables().iter().zip(row);
                cells
                    .filter_map(|(v, t)| Some((v.clone(), t.clone()?)))
                    .collect()
            };
            let mut got: Vec<Binding> = r.rows().iter().map(solution).collect();
            got.sort();
            assert_eq!(got, expected, "round {round}: {query}\n{doc}");
            queries += 1;
            found += usize::from(!optional && !expected.is_empty());
        }
    }
    assert!(queries > 1_800 && found > 500, "{found} of {queries}");
}

#[test]
fn shorthands_are_the_triples_they_stand_for() {
    let s = parse(
        "PREFIX : <http://example.org/>
         :alice :age 34 {| :source :census ; :year 2020 |} ~ :r1 {| :source :guess |} .
         :bob :age 27 . << :bob :age 28 ~ :r2 >> :source :guess .
         :r3 :says <<( :bob :knows <<( :alice :age 34 )>> )>> .
         :x a :T {| :source :census |} .",
        Format::Turtle,
    );
    let prologue = "PREFIX : <http://example.org/>
                    PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>";
    for (short, long, solutions) in [
        // Reified triples (section 4.2.4 of SPARQL 1.2) as subjects, as objects and alone.
        (
            "<< ?who :age ?age >> :source ?source",
            "_:r rdf:reifies <<( ?who :age ?age )>> . _:r :source ?source",
            3,
        ),
        (
            "<< ?who :age ?age ~ ?r >> :source :guess",
            "?r rdf:reifies <<( ?who :age ?age )>> . ?r :source :guess",
            2,
        ),
        (
            "<< ?who :age ?age ~ :r2 >>",
            ":r2 rdf:reifies <<( ?who :age ?age )>>",
            1,
        ),
        (
            "<< ?who a ?c >> .",
            "[] rdf:reifies <<( ?who rdf:type ?c )>>",
            1,
        ),
        // Annotations: on a triple that must hold, unlike that of :r2.
        (
            "?who :age ?age {| :source ?source |}",
            "?who :age ?age . _:r rdf:reifies <<( ?who :age ?age )>> . _:r :source ?source",
            2,
        ),
        (
            "?who :age ?age ~ ?r",
            "?who :age ?age . ?r rdf:reifies <<( ?who :age ?age )>>",
            2,
        ),
        (
            "?who :age ?age {| :source ?x |} {| :source ?y |}",
            "?who :age ?age . _:r rdf:reifies <<( ?who :age ?age )>> . _:r :source ?x .
             _:s rdf:reifies <<( ?who :age ?age )>> . _:s :source ?y",
            4,
        ),
        (
            "?who :age ?age ~ ?r {| :source ?x |} ~ :r1 {| :source ?y |}",
            "?who :age ?age . ?r rdf:reifies <<( ?who :age ?age )>> . ?r :source ?x .
             :r1 rdf:reifies <<( ?who :age ?age )>> . :r1 :source ?y",
            2,
        ),
        (
            ":alice :age ?age ~ ?r ~ {| :year ?y |}",
            ":alice :age ?age . ?r rdf:reifies <<( :alice :age ?age )>> .
             _:s rdf:reifies <<( :alice :age ?age )>> . _:s :year ?y",
            2,
        ),
        (
            "?x a :T {| :source ?y |} , ?c",
            "?x a :T . _:r rdf:reifies <<( ?x a :T )>> . _:r :source ?y . ?x a ?c",
            1,
        ),
        // A path as the predicate of an annotation, and triple terms in triple terms.
        (
            "?who :age ?age {| (:source|:year) ?y |}",
            "?who :age ?age . ?r rdf:reifies <<( ?who :age ?age )>> . ?r (:source|:year) ?y",
            3,
        ),
        (
            "?r :says <<( ?who ?knows <<( ?a ?p ?age )>> )>>",
            "?r :says ?t FILTER(isTRIPLE(?t)) BIND(SUBJECT(?t) AS ?who)
             BIND(PREDICATE(?t) AS ?knows) BIND(OBJECT(?t) AS ?o) BIND(SUBJECT(?o) AS ?a)
             BIND(PREDICATE(?o) AS ?p) BIND(OBJECT(?o) AS ?age) FILTER(BOUND(?age))",
            1,
        ),
    ] {
        let rows = |pattern: &str| -> Vec<Vec<String>> {
            let q = format!("{prologue} SELECT * {{ {pattern} }}");
            let r = sparql::query(&s, &q, &QueryOptions::default());
            let r = r.unwrap_or_else(|e| panic!("{q}: {e}"));
            let r = r.solutions().unwrap();
            let mut names: Vec<&String> = r.variables().iter().collect();
            names.retain(|v| short.contains(&format!("?{v}")));
            names.sort();
            let cell = |i, v: &str| r.get(i, v).map_or("-".into(), Term::to_string);
            let row = |i| {
                names
                    .iter()
                    .map(|v| format!("{v}={}", cell(i, v)))
                    .collect()
            };
            let mut rows: Vec<Vec<String>> = (0..r.len()).map(row).collect();
            rows.sort();
            rows
        };
        let got = rows(short);
        assert_eq!(got, rows(long), "{short}");
        assert_eq!(got.len(), solutions, "{short}: {got:?}");
    }
    // A subject that no triple can have makes a pattern without solutions, not an error.
    for pattern in [
        "<<( :bob :age 27 )>> ?p ?o",
        "<<( ?s ?p ?o )>> ?q ?z",
        "27 ?p ?o",
        "?r rdf:reifies <<( 27 ?p ?o )>>",
    ] {
        let q = format!("{prologue} ASK {{ {pattern} }}");
        let r = sparql::query(&s, &q, &QueryOptions::default());
        let r = r.unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(r.boolean(), Some(false), "{pattern}");
    }
}

#[test]
fn paths_end_at_triple_terms() {
    let s = parse(
        "PREFIX : <http://example.org/>
         :r :says <<( :a :b 1 )>> . :s :denies <<( :a :b 2 )>> . :x :p :y .",
        Format::Turtle,
    );
    for (pattern, solutions) in [
        // An alternative is a union, whose triple terms are matched after it.
        ("?r (:says|:denies) <<( ?a ?b ?c )>>", 2),
        (
            "?r :says <<( ?a :b ?c )>> ; (:says|:denies) <<( :a ?b ?c )>>",
            1,
        ),
        ("?r !:p <<( ?a ?b ?c )>>", 2),
        // :r and the two terms themselves.
        ("?r :says? <<( ?a ?b ?c )>>", 3),
        ("?r :says* <<( :a :b 2 )>>", 1),
        // A path of length zero leads from a term to itself, whether the data has it or not, also
        // if the values of its parts come first.
        ("<<( :x :b 3 )>> :says? <<( ?a ?b ?c )>>", 1),
        ("?a :p :y . <<( :x :b 3 )>> :says? <<( ?a ?b ?c )>>", 1),
        (
            "VALUES (?a ?b ?c) { (:x :b 3) (:x :b 4) } <<( :x :b 3 )>> :says? <<( ?a ?b ?c )>>",
            1,
        ),
    ] {
        let q = format!("PREFIX : <http://example.org/> SELECT * {{ {pattern} }}");
        let rows = select(&s, &q);
        assert_eq!(rows.len(), solutions, "{pattern}: {rows:?}");
    }
}

#[test]
fn functions_take_triple_terms_and_base_directions() {
    let s = parse("", Format::Turtle);
    for (expression, expected) in [
        // $t is a triple term, $n(x) one with the object x.
        ("$t", "<<( <urn:s> <urn:p> \"o\" )>>"),
        (
            "<<( <urn:s> <urn:p> 'o' )>>",
            "<<( <urn:s> <urn:p> \"o\" )>>",
        ),
        ("SUBJECT($t)", "<urn:s>"),
        ("PREDICATE($t)", "<urn:p>"),
        ("OBJECT($t)", "\"o\""),
        ("OBJECT(OBJECT($n($t)))", "\"o\""),
        ("isBLANK(SUBJECT(TRIPLE(BNODE(), <urn:p>, $t)))", "true"),
        ("sameTerm($t, <<( <urn:s> <urn:p> 'o' )>>)", "true"),
        ("isTRIPLE($t)", "true"),
        ("isTRIPLE('<<( <urn:s> <urn:p> 1 )>>')", "false"),
        ("isTRIPLE(<urn:s>)", "false"),
        ("isTRIPLE(?none)", "-"),
        (
            "isIRI($t) || isBLANK($t) || isLITERAL($t) || isNUMERIC($t)",
            "false",
        ),
        // The subject is an IRI or a blank node, the predicate an IRI; otherwise it is an error.
        ("TRIPLE('s', <urn:p>, 'o')", "-"),
        ("TRIPLE($t, <urn:p>, 'o')", "-"),
        ("TRIPLE(<urn:s>, 'p', 'o')", "-"),
        ("TRIPLE(<urn:s>, BNODE(), 'o')", "-"),
        ("TRIPLE(<urn:s>, <urn:p>, ?none)", "-"),
        ("<<( <urn:s> ?none 'o' )>>", "-"),
        ("SUBJECT(<urn:s>)", "-"),
        ("PREDICATE('p')", "-"),
        ("OBJECT(BNODE())", "-"),
        ("STR($t)", "-"),
        ("!$t", "-"),
        // `=` compares part by part; what cannot be compared matters if the rest is equal.
        ("$n(1) = $n(1.0)", "true"),
        ("$n(1) != $n(2)", "true"),
        ("$n($n(1)) = $n($n(1.0))", "true"),
        ("$n(1) = $n('1')", "false"),
        ("$n('1'^^<urn:d>) = $n('2'^^<urn:d>)", "-"),
        ("$n('1'^^<urn:d>) = $n('1'^^<urn:d>)", "true"),
        (
            "TRIPLE(<urn:x>, <urn:p>, '1'^^<urn:d>) = $n('2'^^<urn:d>)",
            "false",
        ),
        ("$n(0e0/0) = $n(0e0/0)", "false"),
        ("sameTerm($n(0e0/0), $n(0e0/0))", "true"),
        ("$t = 'o'", "false"),
        ("$t = <urn:s>", "false"),
        ("$t IN (1, <urn:s>, $t)", "true"),
        ("$t < $t", "-"),
        // Base directions.
        ("LANG('abc'@en--ltr)", "\"en\""),
        ("LANGDIR('abc'@en--rtl)", "\"rtl\""),
        ("LANGDIR('abc'@en)", "\"\""),
        ("LANGDIR(1)", "\"\""),
        ("LANGDIR(<urn:s>)", "-"),
        ("LANGDIR($t)", "-"),
        (
            "hasLANG('abc'@en--ltr) && hasLANG('abc'@en) && hasLANGDIR('abc'@en--ltr)",
            "true",
        ),
        (
            "hasLANG('abc') || hasLANG(<urn:s>) || hasLANGDIR('abc'@en) || hasLANGDIR(1)",
            "false",
        ),
        ("STRLANGDIR('abc', 'en', 'ltr')", "\"abc\"@en--ltr"),
        ("STRLANGDIR('abc', 'en', 'LTR')", "-"),
        ("STRLANGDIR('abc', 'en', '')", "-"),
        ("STRLANGDIR('abc', '', 'ltr')", "-"),
        ("STRLANGDIR('abc'@en, 'en', 'ltr')", "-"),
        ("STRLANGDIR(123, 'en', 'ltr')", "-"),
        ("sameTerm('abc'@EN--ltr, 'abc'@en--ltr)", "true"),
        ("'abc'@en--ltr = 'abc'@en--ltr", "true"),
        ("sameTerm('abc'@en--ltr, 'abc'@en--rtl)", "false"),
        ("STR('abc'@en--ltr)", "\"abc\""),
        (
            "DATATYPE('abc'@en--ltr)",
            "<http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString>",
        ),
        ("SUBSTR('foobar'@en--ltr, 4)", "\"bar\"@en--ltr"),
        ("CONCAT('foo'@en--ltr, 'bar'@en--ltr)", "\"foobar\"@en--ltr"),
        ("CONCAT('foo'@en--ltr, 'bar'@en)", "\"foobar\""),
        ("CONTAINS('abc'@en--ltr, 'b')", "true"),
        ("CONTAINS('abc'@en--ltr, 'b'@en)", "-"),
        // No range matches the empty tag, and the empty range no tag.
        ("langMatches('en-GB', 'EN')", "true"),
        ("langMatches('en', '')", "false"),
        ("langMatches('', '')", "false"),
        ("langMatches(LANG('abc'), '*')", "false"),
        // Any number of `!`.
        ("!!'x'", "true"),
        ("!!!0", "true"),
        ("!!!!0", "false"),
        ("!!?none", "-"),
    ] {
        let t = "TRIPLE(<urn:s>, <urn:p>, 'o')";
        let expression = expression.replace("$t", t);
        let expression = expression.replace("$n(", "TRIPLE(<urn:s>, <urn:p>, ");
        let expected = match expected {
            "true" | "false" => format!("\"{expected}\"^^<boolean>"),
            other => other.into(),
        };
        assert_eq!(value(&s, &expression), expected, "{expression}");
    }
    // A term that no snapshot can hold is an error of the query, not one of the expression, which
    // `COALESCE` or an unbound variable would hide.
    let nested = |n: usize| {
        let bind = |i| format!("BIND(TRIPLE(<urn:s>, <urn:p>, ?t{}) AS ?t{i})", i - 1);
        let binds: String = (1..=n).map(bind).collect();
        format!("SELECT ?t{n} {{ VALUES ?t0 {{ 1 }} {binds} }}")
    };
    let deepest = &select(&s, &nested(64))[0][0];
    assert_eq!(deepest.matches("<<(").count(), 64);
    let r = sparql::query(&s, &nested(65), &QueryOptions::default());
    assert!(matches!(r, Err(Error::LimitExceeded(_))), "{r:?}");
}

#[test]
fn triple_terms_are_ordered_by_their_parts() {
    // From the first to the last: by the subject, the predicate, then the object, each as if it
    // were alone.
    let ordered = [
        "<urn:z>",
        "'z'",
        "<<( _:b <urn:p> 1 )>>",
        "<<( <urn:s> <urn:a> 9 )>>",
        "<<( <urn:s> <urn:p> <urn:o> )>>",
        "<<( <urn:s> <urn:p> 9 )>>",
        "<<( <urn:s> <urn:p> 10.0 )>>",
        "<<( <urn:s> <urn:p> <<( <urn:s> <urn:p> 9 )>> )>>",
        "<<( <urn:s> <urn:p> <<( <urn:s> <urn:p> 10 )>> )>>",
        "<<( <urn:s1> <urn:p> 1 )>>",
    ];
    let mut doc = String::new();
    for (i, t) in ordered.iter().enumerate().rev() {
        doc += &format!("<urn:x{i}> <urn:v> {t} .\n");
    }
    let s = parse(&doc, Format::Turtle);
    let subjects = |order: &str| -> Vec<String> {
        let q = format!("SELECT ?x {{ ?x <urn:v> ?v }} ORDER BY {order}(?v)");
        select(&s, &q).concat()
    };
    let mut expected: Vec<String> = (0..ordered.len()).map(|i| format!("<urn:x{i}>")).collect();
    assert_eq!(subjects("ASC"), expected);
    expected.reverse();
    assert_eq!(subjects("DESC"), expected);
    let q = "SELECT ?x { { SELECT (MAX(?w) AS ?v) { ?y <urn:v> ?w } } ?x <urn:v> ?v }";
    assert_eq!(select(&s, q), [["<urn:x9>"]]);
}

#[test]
fn equal_values_leave_the_order_to_the_next_condition() {
    // In each line the terms of one value, in the order of the subjects and not of their texts.
    let doc = "PREFIX : <urn:> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
        :a :v 1.0 . :b :v 1e0 . :c :v 01 . :d :v '1'^^xsd:float . :e :v 1 .
        :f :v 2 .
        :g :v true . :h :v '1'^^xsd:boolean .
        :i :v '2026-01-01T01:00:00+01:00'^^xsd:dateTime . :j :v '2026-01-01T00:00:00Z'^^xsd:dateTime .
        :k :v '2026-01-01Z'^^xsd:date . :l :v '2026-01-01+00:00'^^xsd:date .
        :m :v <<( :s :p 1 )>> . :n :v <<( :s :p 1.0 )>> .";
    let groups = ["abcde", "f", "gh", "ij", "kl", "mn"];
    let s = parse(doc, Format::Turtle);
    let subjects = |order: &str| -> String {
        let rows = select(&s, &format!("SELECT ?x {{ ?x <urn:v> ?v }} {order}"));
        let last = |row: &Vec<String>| row[0].chars().nth_back(1).unwrap();
        rows.iter().map(last).collect()
    };
    let reversed = |text: &str| text.chars().rev().collect::<String>();
    let downwards: Vec<&str> = groups.iter().rev().copied().collect();
    let all = groups.concat();
    assert_eq!(subjects("ORDER BY ?v ?x"), all);
    assert_eq!(subjects("ORDER BY DESC(?v) DESC(?x)"), reversed(&all));
    assert_eq!(subjects("ORDER BY DESC(?v) ?x"), downwards.concat());
    assert_eq!(
        subjects("ORDER BY ?v DESC(?x)"),
        reversed(&downwards.concat())
    );
    // Without another condition they stay in the order of the solutions.
    let unsorted = subjects("");
    let stable = groups.map(|g| unsorted.replace(|c| !g.contains(c), ""));
    assert_eq!(subjects("ORDER BY ?v"), stable.concat());
    let q = "SELECT (MIN(?v) AS ?lo) (MAX(?v) AS ?hi) { VALUES ?v { 01 1.0 1 } }";
    let first = "\"01\"^^<http://www.w3.org/2001/XMLSchema#integer>";
    assert_eq!(select(&s, q), [[first, first]]);
}

#[test]
fn a_filter_in_a_group_of_its_own_does_not_see_the_solutions_before_an_optional() {
    let s = parse(
        "PREFIX : <urn:> :b1 :title 'T1' ; :price 10 . :b2 :title 'T2' ; :price 20 .",
        Format::Turtle,
    );
    let price = "?b <urn:price> ?p FILTER(?t = 'T2')";
    for (optional, prices) in [
        (price.to_string(), 1),
        ("{ ?b <urn:price> ?p } FILTER(?t = 'T2')".into(), 1),
        (format!("{{ {price} }}"), 0),
        (format!("{{ {{ {price} }} }}"), 0),
        (format!("{{ {price} }} UNION {{ {price} }}"), 0),
        ("{ ?b <urn:price> ?p FILTER(!BOUND(?t)) }".into(), 2),
    ] {
        let q = format!("SELECT ?p {{ ?b <urn:title> ?t OPTIONAL {{ {optional} }} }}");
        let rows = select(&s, &q);
        let found = rows.iter().filter(|row| row[0] != "-").count();
        assert_eq!((rows.len(), found), (2, prices), "{q}");
    }
}

#[test]
fn templates_make_triple_terms() {
    let prologue = "PREFIX : <http://example.org/>
                    PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>";
    let s = parse(
        "PREFIX : <http://example.org/>
         :a :p :b {| :since 1 |} . :a :p 2 . :c :q [ :p 3 ] .",
        Format::Turtle,
    );
    for (query, expected) in [
        (
            "CONSTRUCT { << ?s ?p ?o >> :from :here } WHERE { ?s ?p ?o FILTER(isIRI(?s)) }",
            "<< :a :p :b >> :from :here . << :a :p 2 >> :from :here .
             << :c :q _:x >> :from :here .",
        ),
        (
            "CONSTRUCT { ?s ?p ?o ~ ?r {| :year ?y |} } WHERE { ?s ?p ?o ~ ?r {| :since ?y |} }",
            ":a :p :b {| :year 1 |} .",
        ),
        // The blank nodes of a template are new in every solution, also in triple terms.
        (
            "CONSTRUCT { _:x :says <<( _:x :p ?o )>> } WHERE { :a :p ?o }",
            "_:1 :says <<( _:1 :p :b )>> . _:2 :says <<( _:2 :p 2 )>> .",
        ),
        // What is no triple term leaves out the triple that it is in, and only that one.
        (
            "CONSTRUCT { :x :says <<( ?o :p ?s )>> , <<( ?s ?o ?s )>> , <<( ?s :p ?none )>> , ?s }
             WHERE { ?s :p ?o FILTER(isIRI(?s)) }",
            ":x :says <<( :b :p :a )>> , <<( :a :b :a )>> , :a .",
        ),
        // The short form is the long one, and its blank nodes are new ones too.
        (
            "CONSTRUCT WHERE { ?s ?p ?o {| ?q ?z |} }",
            ":a :p :b {| :since 1 |} . :a :p :b ~ _:other .",
        ),
        (
            "CONSTRUCT WHERE { :c :q _:x . _:x :p ?o }",
            ":c :q [ :p 3 ] .",
        ),
        (
            "CONSTRUCT WHERE { ?s ?p [] }",
            ":a :p [] , [] . :c :q [] . [] :p [] . [] :since [] ; rdf:reifies [] .",
        ),
    ] {
        let q = format!("{prologue} {query}");
        let r = sparql::query(&s, &q, &QueryOptions::default());
        let got = r.unwrap_or_else(|e| panic!("{q}: {e}"));
        let got = got.to_dataset().unwrap();
        let expected = format!("{prologue} {expected}");
        let expected = rdf::parse_dataset(&expected, Format::Turtle, None).unwrap();
        assert!(
            got.is_isomorphic(&expected, &Default::default()).unwrap(),
            "{query}\n{}",
            got.to_nquads()
        );
    }
    // A template cannot make a term that no snapshot can hold.
    let deep = "<<( <urn:s> <urn:p> ".repeat(64) + "1" + &" )>>".repeat(64);
    let s = parse(&format!("<urn:a> <urn:b> {deep} ."), Format::Turtle);
    let q = "CONSTRUCT { ?s ?p <<( ?s ?p ?o )>> } WHERE { ?s ?p ?o }";
    let r = sparql::query(&s, q, &QueryOptions::default());
    assert!(matches!(r, Err(Error::LimitExceeded(_))), "{r:?}");
}

#[test]
fn errors_in_triple_terms_have_a_position() {
    // (`§` marks where the error is reported.)
    for (text, cause) in [
        ("ASK { ?s ?p ?o ~ ?r §?q }", "expected '.'"),
        ("ASK { ?s ?p ?o §?q ?r ?z }", "expected '.'"),
        ("ASK { << ?s ?p ?o §; >> }", "expected '>>'"),
        ("ASK { ?s <urn:p>/<urn:q> ?o §{| <urn:r> 1 |} }", "path"),
        ("ASK { ?s <urn:p>* ?o §~ <urn:r> }", "path"),
        ("ASK { ?s ?p ?o {| §|} }", "expected"),
        ("ASK { ?s ?p <<( ?s §[] ?o )>> }", "expected"),
        ("ASK { ?s ?p <<( ?s ?p §<< ?s ?p ?o >> )>> }", "expected"),
        ("ASK { << ?s ?p §[ ?p ?o ] >> }", "expected"),
        ("ASK { VALUES ?t { <<( §?s <urn:p> 1 )>> } }", "expected"),
        (
            "ASK { VALUES ?t { <<( <urn:s> <urn:p> §_:b )>> } }",
            "expected",
        ),
        ("ASK { BIND(<<( §_:b ?p ?o )>> AS ?t) }", "expected"),
        ("ASK { BIND(§<< ?s ?p ?o >> AS ?t) }", "expected"),
        ("VERSION §\"1.3\" ASK {}", "version"),
        ("VERSION §\"\"\"1.2\"\"\" ASK {}", "version"),
        ("ASK { ?s ?p 'x'§@en--up }", "direction"),
        ("ASK { ?s ?p §\u{2192} }", "unexpected character"),
        ("ASK { ?s ?p <<( ?s ?p ?o §)}", "expected ')>>'"),
        // An update cannot delete what a new blank node reifies: no such triple is there.
        (
            "DELETE { ?s ?p ?o §{| ?q ?z |} } WHERE { ?s ?p ?o }",
            "~ ?r",
        ),
        ("DELETE DATA { §<< <urn:s> <urn:p> 1 >> <urn:q> 2 }", "~ ?r"),
        ("DELETE WHERE { ?s ?p ?o §~ }", "~ ?r"),
        (
            "INSERT DATA { <urn:s> <urn:p> <<( <urn:s> <urn:p> §?o )>> }",
            "variable",
        ),
    ] {
        let at = text.find('§').unwrap();
        let marked = text.replace('§', "");
        let update = ["DELETE", "INSERT"].iter().any(|k| text.starts_with(k));
        let r = if update {
            Update::parse(&marked, None).map(|_| ())
        } else {
            Query::parse(&marked, None).map(|_| ())
        };
        match r {
            Err(Error::QuerySyntax { message, position }) => {
                assert_eq!(position, at, "{text}: {message}");
                assert!(message.contains(cause), "{text}: {message}");
            }
            other => panic!("{text}: {other:?}"),
        }
    }
    for text in [
        "VERSION '1.2-basic' PREFIX : <urn:> VERSION \"1.1\" ASK {}",
        "ASK { ?s ?p ?o~?r{|?q ?z|}~<urn:r>. ?r?p<<(?s?p?o)>> }",
        "ASK { <<?s ?p 1>>?q<<<urn:s><urn:p><urn:o>>> }",
        // Where an operator can stand, `<<` is `<` before an IRI, as in SPARQL 1.1.
        "ASK { ?s ?p ?o FILTER(?o<<http://www.w3.org/2001/XMLSchema#integer>('5')) }",
        "ASK { ?s ?p ?o FILTER(?o=<<(<urn:s> <urn:p> 1)>>) }",
    ] {
        let r = Query::parse(text, None);
        assert!(r.is_ok(), "{text}: {r:?}");
    }
    // Triple terms nest as deep as in RDF.
    let nested =
        |n: usize, inner: &str| "<<( <urn:s> <urn:p> ".repeat(n) + inner + &" )>>".repeat(n);
    for inner in ["1", "?x"] {
        let r = Query::parse(&format!("ASK {{ ?s ?p {} }}", nested(64, inner)), None);
        assert!(r.is_ok(), "{r:?}");
        for text in [
            format!("ASK {{ ?s ?p {} }}", nested(65, inner)),
            format!("ASK {{ ?s ?p {} ~ ?r }}", nested(64, inner)),
            format!("ASK {{ << ?s ?p {} >> }}", nested(64, inner)),
        ] {
            match Query::parse(&text, None) {
                Err(Error::QuerySyntax { message, .. }) => {
                    assert!(message.contains("64 levels"), "{message}");
                }
                other => panic!("{text}: {other:?}"),
            }
        }
    }
}

#[test]
fn no_text_stops_the_parser() {
    let fragments = [
        "ASK",
        "SELECT",
        "*",
        "{",
        "}",
        "(",
        ")",
        "[",
        "]",
        "<<",
        ">>",
        "<<(",
        ")>>",
        "{|",
        "|}",
        "~",
        "<urn:a>",
        "?x",
        "$",
        "?",
        "_:b",
        "_:",
        "a",
        "a:b",
        ":",
        "'x'",
        "\"",
        "'''",
        "\\",
        "@en",
        "@en--ltr",
        "@",
        "--",
        "^",
        "^^",
        "1",
        "1.",
        "1e",
        ".",
        ",",
        ";",
        "|",
        "||",
        "&",
        "&&",
        "=",
        "!",
        "<",
        ">",
        "<=",
        "+",
        "-",
        "/",
        "%",
        "#",
        "\n",
        "WHERE",
        "FILTER",
        "BIND",
        "AS",
        "INSERT",
        "DATA",
        "DELETE",
        "VALUES",
        "VERSION",
        "é",
        "→",
        "\u{1F600}",
        "\u{0}",
        "\\u0041",
        "\\uD800",
        "<urn:\\u123",
        "<urn:\\U0001F60",
        "'\\u123",
        "1.e",
    ];
    let mut rng = Rng(12);
    for _ in 0..20_000 {
        let starts = ["", "ASK { ", "ASK { ?s ?p ", "INSERT DATA { ", "SELECT ("];
        let mut text = String::from(rng.pick(&starts));
        for _ in 0..rng.below(12) {
            text += rng.pick(&fragments);
            text += rng.pick(&["", " "]);
        }
        for position in [
            Query::parse(&text, None).err(),
            Update::parse(&text, None).err(),
        ]
        .into_iter()
        .flatten()
        {
            match position {
                Error::QuerySyntax { position, .. } => {
                    assert!(text.is_char_boundary(position), "{text:?}");
                }
                other => panic!("{text:?}: {other:?}"),
            }
        }
    }
}

#[test]
fn escapes_in_iris_are_those_of_turtle() {
    // `UCHAR ::= '\u' HEX HEX HEX HEX | '\U' HEX HEX HEX HEX HEX HEX HEX HEX`
    for (escape, expected) in [
        (r"\u0041", Some("A")),
        (r"\u00e9\u00E9", Some("éé")),
        (r"\U0001F600é", Some("\u{1F600}é")),
        (r"\u00411", Some("A1")),
        (r"\u123é", None),
        (r"\u12é4", None),
        (r"\U0001F60é", None),
        (r"\u12zz", None),
        (r"\u+041", None),
        (r"\U+0000041", None),
        (r"\uD800", None),
        (r"\U00110000", None),
    ] {
        let iri = format!("<http://ex/{escape}>");
        let query = format!("SELECT ?x {{ VALUES ?x {{ {iri} }} }}");
        let at = query.find('\\').unwrap();
        let turtle = rdf::parse(
            &format!("{iri} <urn:p> 1 ."),
            Format::Turtle,
            &ParseOptions::default(),
            "test",
        );
        assert_eq!(turtle.is_ok(), expected.is_some(), "Turtle: {iri}");
        match (Query::parse(&query, None), expected) {
            (Ok(_), Some(end)) => {
                let s = turtle.unwrap();
                assert_eq!(select(&s, &query), [[format!("<http://ex/{end}>")]]);
                let objects = select(&s, &format!("SELECT ?o {{ {iri} ?p ?o }}"));
                assert_eq!(objects.len(), 1, "{iri}");
            }
            (Err(Error::QuerySyntax { position, .. }), None) => assert_eq!(position, at, "{iri}"),
            (other, _) => panic!("{iri}: {other:?}"),
        }
        let update = Update::parse(&format!("INSERT DATA {{ {iri} <urn:p> 1 }}"), None);
        assert_eq!(update.is_ok(), expected.is_some(), "update: {iri}");
    }
}

#[test]
fn an_exponent_has_digits() {
    // The longest token wins: without digits the `e` starts the next one, as in Turtle.
    let prefixes = "PREFIX ex: <http://ex/> PREFIX Ex: <http://Ex/> PREFIX e: <http://e/>";
    for triples in [
        "ex:s ex:p 1.ex:a ex:q ex:b",
        "ex:s ex:p -1.ex:a ex:q ex:b",
        "ex:s ex:p 1.Ex:a ex:q ex:b",
        "ex:s ex:p 1.5.ex:a ex:q ex:b",
        "ex:s ex:p 1.e5.ex:a ex:q ex:b",
        "ex:s ex:p (1ex:a 1.5e:a 1e5ex:a)",
        "ex:s ex:p 1.e5, 1.E+5, 1.5e-1, 1e5, .5e1, +1.e5",
    ] {
        let s = parse(&format!("{prefixes} {triples} ."), Format::Turtle);
        let query = format!("{prefixes} CONSTRUCT {{ {triples} }} {{}}");
        let result = sparql::query(&s, &query, &QueryOptions::default())
            .unwrap_or_else(|e| panic!("{triples}: {e}"));
        let expected = rdf::to_dataset(&s).unwrap();
        let got = result.to_dataset().unwrap();
        assert!(
            got.is_isomorphic(&expected, &Default::default()).unwrap(),
            "{triples}: {}",
            got.to_nquads()
        );
    }
    for text in [
        "ASK { ?s ?p 1^e }",
        "ASK { ?s ?p 1.^e+ }",
        "ASK { FILTER(1.5^e-) }",
    ] {
        let at = text.find('^').unwrap();
        match Query::parse(&text.replace('^', ""), None) {
            Err(Error::QuerySyntax { position, .. }) => assert_eq!(position, at, "{text}"),
            other => panic!("{text}: {other:?}"),
        }
    }
}

#[test]
fn escapes_stand_only_in_iris_and_strings() {
    // SPARQL 1.1 allows them everywhere; the W3C tests `codepoint-escapes` of SPARQL 1.2 do not
    // (see docs/sparql.md).
    for text in [
        r"SELECT ^?\u0061 { ?a ?b ?c }",
        r"SELECT ?a^\u0062 { ?a ?b ?c }",
        r"^\u0041SK {}",
        r"ASK { ?é ?p ^\u0031 }",
        r"PREFIX é: <urn:> ASK { ?s ?p é:a^\u0062 }",
    ] {
        let at = text.find('^').unwrap();
        match Query::parse(&text.replace('^', ""), None) {
            Err(Error::QuerySyntax { position, .. }) => assert_eq!(position, at, "{text}"),
            other => panic!("{text}: {other:?}"),
        }
    }
    // In a string an escaped quotation mark or backslash is a character like any other.
    let s = parse("", Format::Turtle);
    assert_eq!(
        select(&s, r#"SELECT ("\u0022\U0001F600\u005Cn" AS ?x) {}"#),
        [["\"\\\"\u{1F600}\\\\n\""]]
    );
}

#[test]
fn solutions_are_multisets_and_paths_follow_the_spec() {
    let s = parse(
        "PREFIX : <http://example.org/>
         :a :p :b , :c . :b :q :d . :c :q :d . :d :p :a . :a :r :d .",
        Format::Turtle,
    );
    // A sequence keeps one solution per intermediate node; a closure one per end.
    assert_eq!(
        select(
            &s,
            "PREFIX : <http://example.org/> SELECT ?o { :a :p/:q ?o }"
        )
        .len(),
        2
    );
    assert_eq!(
        select(
            &s,
            "PREFIX : <http://example.org/> SELECT ?o { :a (:p/:q)+ ?o }"
        ),
        [["<http://example.org/d>"]]
    );
    // An alternative is a union: two routes, two solutions.
    assert_eq!(
        select(
            &s,
            "PREFIX : <http://example.org/> SELECT ?x { :a (:r|:p/:q) ?x }"
        )
        .len(),
        3
    );
    // Zero-length paths: a constant matches itself even outside the graph.
    assert_eq!(
        select(
            &s,
            "SELECT ?x { <http://nowhere/> <http://example.org/p>* ?x }"
        ),
        [["<http://nowhere/>"]]
    );
    // Whatever else binds the other end, or if EXISTS puts the constant there. A path between
    // two variables matches only nodes of the graph to themselves.
    let kept = |pattern: &str| {
        let q = format!("PREFIX : <http://example.org/> SELECT * {{ {pattern} }}");
        select(&s, &q).len()
    };
    for (path, values, solutions) in [
        ("<urn:z> :p* ?x", "<urn:z>", 1),
        ("<urn:z> :p? ?x", "<urn:z>", 1),
        ("?x :p* <urn:z>", "<urn:z>", 1),
        ("?x :p? <urn:z>", "<urn:z>", 1),
        ("<urn:z> (:p|:q)* ?x", "<urn:z> :a UNDEF", 2),
        ("7 (:p/:q)* ?x", "7", 1),
        ("?x :p* ?x", "<urn:z> :a", 1),
        ("?x :p* ?y", "<urn:z>", 0),
        ("?y :p? ?x", "<urn:z> :a", 2),
        // One step at least: the sequence meets in a variable, which <urn:z> is not a value of.
        ("<urn:z> (:p?/:q?)+ ?x", "<urn:z>", 0),
        ("?x (:p?/:q?/:r?)+ <urn:z>", "<urn:z>", 0),
        ("<urn:z> (:p?/:q?)* ?x", "<urn:z>", 1),
        (":a (:p?/:q?)+ ?x", ":a :d", 2),
    ] {
        let values = format!("VALUES ?x {{ {values} }}");
        assert_eq!(kept(&format!("{values} {path}")), solutions, "{path}");
        assert_eq!(kept(&format!("{path} {values}")), solutions, "{path}");
        assert_eq!(kept(&format!("{{ {path} }} {values}")), solutions, "{path}");
    }
    let missing = "VALUES ?x { <urn:z> } FILTER EXISTS";
    assert_eq!(kept(&format!("{missing} {{ ?x :p* ?y }}")), 1);
    assert_eq!(kept(&format!("{missing} {{ ?y :p? ?x }}")), 1);
    assert_eq!(kept(&format!("{missing} {{ ?x :p+ ?y }}")), 0);
    assert_eq!(kept(&format!("{missing} {{ ?x (:p?/:q?)+ ?y }}")), 0);
    // Negated property sets, forward and inverse.
    assert_eq!(
        select(
            &s,
            "PREFIX : <http://example.org/> SELECT ?x { :a !(:p) ?x }"
        ),
        [["<http://example.org/d>"]]
    );
    assert_eq!(
        select(
            &s,
            "PREFIX : <http://example.org/> SELECT ?x { :a !(^:r) ?x }"
        ),
        [["<http://example.org/d>"]]
    );
    // They are sets: one solution per pair, however many predicates link it. An alternative is a
    // union, also between the forward and the inverse predicates.
    let s = parse(
        "PREFIX : <http://example.org/> :a :p :b ; :q :b , :c ; :r :c . :b :p :a . :a :p :a .
         :g { :a :p :b ; :q :b }",
        Format::TriG,
    );
    let count = |pattern: &str| {
        let q = format!("PREFIX : <http://example.org/> SELECT * {{ {pattern} }}");
        select(&s, &q).len()
    };
    for (pattern, solutions) in [
        (":a !:z :b", 1),
        (":a !() ?x", 3),
        ("?x !(:z|:q) ?y", 4),
        ("?x !:p :c", 1),
        (":b !^:z ?x", 1),
        ("?x !^:z ?y", 4),
        (":a !(:z|^:z) :b", 2),
        (":a !(:z|^:z) :a", 2),
        (":a (:p|:q) :b", 2),
        (":a (!:z)+ ?x", 3),
        (":c (!^:z)/(!:r) ?x", 3),
        ("GRAPH ?g { ?x !:z ?y }", 1),
        (":a !:p ?x . ?x !:p ?y", 0),
    ] {
        assert_eq!(count(pattern), solutions, "{pattern}");
    }
    // Cycles terminate.
    assert_eq!(
        select(
            &s,
            "PREFIX : <http://example.org/> SELECT ?x { :a (:p|:q)* ?x }"
        )
        .len(),
        3
    );
}

#[test]
fn options_bindings_seed_and_now() {
    let s = parse(
        "<http://example.org/a> <http://example.org/p> \"1\", \"2\" .",
        Format::Turtle,
    );
    let mut options = QueryOptions::default();
    options
        .bindings
        .push(("o".into(), Term::from(rdf::Literal::string("2"))));
    let r = sparql::query(&s, "SELECT ?s ?o { ?s ?p ?o }", &options).unwrap();
    assert_eq!(r.solutions().unwrap().len(), 1);
    // The initial solution of the outermost group: an OPTIONAL keeps it.
    let r = sparql::query(&s, "SELECT ?o ?s { OPTIONAL { ?s ?p ?o } }", &options).unwrap();
    assert_eq!(
        r.solutions().unwrap().get(0, "s").unwrap().to_string(),
        "<http://example.org/a>"
    );
    options
        .bindings
        .push(("?o".into(), Term::from(rdf::Literal::string("1"))));
    let e = sparql::query(&s, "ASK {}", &options).unwrap_err();
    assert!(e.to_string().contains("?o is bound twice"), "{e}");
    // RAND, UUID and STRUUID are deterministic sequences of the seed.
    let q = "SELECT (RAND() AS ?r) (STRUUID() AS ?u) {}";
    let run = |seed: u64| {
        let o = QueryOptions {
            seed,
            ..Default::default()
        };
        sparql::query(&s, q, &o).unwrap()
    };
    assert_eq!(run(7), run(7));
    assert_ne!(run(7), run(8));
    // NOW() is the `now` option; Chronograph never reads a clock.
    let e = sparql::query(&s, "SELECT (NOW() AS ?t) {}", &QueryOptions::default()).unwrap_err();
    assert!(e.to_string().contains("now"), "{e}");
    let o = QueryOptions {
        now: Some("2024-05-01T10:00:00Z".into()),
        ..Default::default()
    };
    let r = sparql::query(&s, "SELECT (YEAR(NOW()) AS ?y) {}", &o).unwrap();
    assert_eq!(
        r.solutions().unwrap().get(0, "y").unwrap().to_string(),
        "\"2024\"^^<http://www.w3.org/2001/XMLSchema#integer>"
    );
    assert!(matches!(
        sparql::query(
            &s,
            "SELECT * {}",
            &QueryOptions {
                now: Some("yesterday".into()),
                ..Default::default()
            }
        ),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn parameters_have_the_names_that_variables_can_have() {
    // The production VARNAME: ranges of characters, those from `later` on only after the first character.
    let ranges = [
        ('0', '9'),
        ('A', 'Z'),
        ('_', '_'),
        ('a', 'z'),
        ('\u{C0}', '\u{D6}'),
        ('\u{D8}', '\u{F6}'),
        ('\u{F8}', '\u{2FF}'),
        ('\u{370}', '\u{37D}'),
        ('\u{37F}', '\u{1FFF}'),
        ('\u{200C}', '\u{200D}'),
        ('\u{2070}', '\u{218F}'),
        ('\u{2C00}', '\u{2FEF}'),
        ('\u{3001}', '\u{D7FF}'),
        ('\u{F900}', '\u{FDCF}'),
        ('\u{FDF0}', '\u{FFFD}'),
        ('\u{10000}', '\u{EFFFF}'),
        ('\u{B7}', '\u{B7}'),
        ('\u{300}', '\u{36F}'),
        ('\u{203F}', '\u{2040}'),
    ];
    let later = 16;
    let is_name = |name: &str| {
        let is_in =
            |c: char, ranges: &[(char, char)]| ranges.iter().any(|&(a, b)| (a..=b).contains(&c));
        name.starts_with(|c| is_in(c, &ranges[..later])) && name.chars().all(|c| is_in(c, &ranges))
    };
    let beside = |c: char, step: i32| char::from_u32((c as i32 + step) as u32);
    let ends = ranges
        .iter()
        .flat_map(|&(a, b)| [Some(a), Some(b), beside(a, -1), beside(b, 1)]);
    let others = "\0\t\n\r ?$-.:,;\"'<>(){}[]#%&/\\|".chars();
    let s = parse("", Format::NTriples);
    let (mut valid, mut invalid) = (0, 0);
    for given in ends.flatten().chain(others).flat_map(|c| {
        [
            format!("{c}"),
            format!("{c}y"),
            format!("x{c}"),
            format!("x{c}y"),
        ]
    }) {
        // `?x` and `$x` are ways to write `x`.
        let name = given.strip_prefix(['?', '$']).unwrap_or(&given);
        let options = QueryOptions {
            bindings: vec![(given.clone(), Term::iri("urn:value").unwrap())],
            ..Default::default()
        };
        match sparql::query(&s, "SELECT * {}", &options) {
            Ok(r) => {
                assert!(is_name(name), "{given:?}");
                let r = r.solutions().unwrap();
                assert_eq!(r.variables(), [name]);
                assert_eq!(r.to_tsv(), format!("?{name}\n<urn:value>\n"));
                valid += 1;
            }
            Err(Error::InvalidArgument(_)) => {
                assert!(!is_name(name), "{given:?}");
                invalid += 1;
            }
            Err(e) => panic!("{given:?}: {e}"),
        }
        // The text of a query agrees.
        let text = format!("SELECT ?{name} {{}}");
        let read = sparql::query(&s, &text, &QueryOptions::default());
        let one = |r: QueryResult| r.solutions().unwrap().variables() == [name];
        assert_eq!(read.is_ok_and(one), is_name(name), "{text:?}");
    }
    assert!(valid > 100 && invalid > 100, "{valid} {invalid}");
}

/// A parallel edge as the tests make it: its ends, the two parts of its key, and its attributes.
struct Raw {
    s: &'static str,
    o: &'static str,
    predicate: &'static str,
    graph: Option<&'static str>,
    attrs: Vec<(&'static str, Value)>,
}

const ATTR: &str = "https://yoichiozaki.github.io/chronograph/attr#";

/// Node IDs of terms, and strings that are none.
const TERMS: [&str; 6] = [
    "urn:a",
    "urn:b",
    "_:x",
    "\"1\"",
    "\"2\"@en",
    "<<( <urn:a> <urn:p> \"1\" )>>",
];
const NO_TERMS: [&str; 6] = [
    "bad id",
    "bad",
    "_:",
    "\"1",
    "\"2\"@EN",
    "<<( <urn:a> <p> \"1\" )>>",
];

impl Raw {
    fn random(rng: &mut Rng) -> Raw {
        let wrong = |rng: &mut Rng| rng.below(80) == 0;
        let node = |rng: &mut Rng, wrong: bool, of: usize| match wrong {
            true => rng.pick(&NO_TERMS),
            false => TERMS[rng.below(of)],
        };
        let (bad_s, bad_o) = (wrong(rng), wrong(rng));
        let subjects = if wrong(rng) { TERMS.len() } else { 3 };
        let tags = Value::from(vec![Value::Int(1)]);
        let attrs: Vec<(&str, Value)> = match rng.below(60) {
            0..4 => vec![("source", "x".into())],
            4..7 => vec![("source", "y".into()), ("urn:q", 1.into())],
            7 => vec![("tags", tags)],
            8 => vec![("source", "x".into()), ("tags", tags)],
            9 => vec![(REIFIES_IRI, "x".into())],
            _ => Vec::new(),
        };
        Raw {
            s: node(rng, bad_s, subjects),
            o: node(rng, bad_o, TERMS.len()),
            predicate: if wrong(rng) {
                "knows"
            } else {
                rng.pick(&["urn:p", "urn:q"])
            },
            graph: match rng.below(100) {
                0 => Some("bad"),
                1 => Some("\"g\""),
                2..27 => Some("urn:g"),
                27..35 => Some("_:x"),
                _ => None,
            },
            attrs,
        }
    }

    fn key(&self) -> String {
        match self.graph {
            Some(g) => format!("{} {g}", self.predicate),
            None => self.predicate.to_string(),
        }
    }

    fn names_a_graph(graph: &str) -> bool {
        !NO_TERMS.contains(&graph) && !graph.starts_with(['"', '<'])
    }

    fn is_triple(&self) -> bool {
        let resource = |id: &str| !NO_TERMS.contains(&id) && !id.starts_with(['"', '<']);
        resource(self.s)
            && !NO_TERMS.contains(&self.o)
            && self.predicate != "knows"
            && self.graph.is_none_or(Raw::names_a_graph)
    }

    /// What a pattern can find in it, each with whether it is a triple: the edge, and what its attributes
    /// are as an annotation. (`None`: no term is there. The reifier is `_:r`.)
    fn triples(&self) -> Vec<([Option<String>; 3], bool)> {
        let some = |s: &str| Some(s.to_string());
        let mut out = vec![(
            [some(self.s), some(self.predicate), some(self.o)],
            self.is_triple(),
        )];
        if self.attrs.is_empty() {
            return out;
        }
        let value = |v: &Value| match v {
            Value::Str(s) => Some(format!("\"{s}\"")),
            Value::Int(i) => Some(format!("\"{i}\"^^<{XSD_INTEGER}>")),
            _ => None,
        };
        let annotation = self.is_triple()
            && self
                .attrs
                .iter()
                .all(|(k, v)| *k != REIFIES_IRI && value(v).is_some());
        let term = |id: &str| match id.starts_with(['_', '"', '<']) {
            true => id.to_string(),
            false => format!("<{id}>"),
        };
        let reified = self.is_triple().then(|| {
            let [s, p, o] = [self.s, self.predicate, self.o].map(term);
            format!("<<( {s} {p} {o} )>>")
        });
        out.push(([some("_:r"), some(REIFIES_IRI), reified], annotation));
        for (k, v) in &self.attrs {
            let p = if k.contains(':') {
                k.to_string()
            } else {
                format!("{ATTR}{k}")
            };
            out.push(([some("_:r"), Some(p), value(v)], annotation));
        }
        out
    }
}

const REIFIES_IRI: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";
const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";

#[test]
fn a_pattern_is_an_error_if_something_fits_that_is_no_triple() {
    let mut rng = Rng(7);
    let (mut errors, mut solutions, mut stopped) = (0, 0, 0);
    for round in 0..2_000 {
        let raw: Vec<Raw> = (0..1 + rng.below(20))
            .map(|_| Raw::random(&mut rng))
            .collect();
        let mut g = Graph::new_multi(true);
        let mut edges: BTreeMap<(&str, &str, String), &Raw> = BTreeMap::new();
        for e in &raw {
            for n in [e.s, e.o] {
                if !g.has_node(n) {
                    g.add_node(n).unwrap();
                }
            }
            // Weights and attributes of nodes concern nobody.
            let weight = [0, 1, 1, 7][rng.below(4)];
            if edges.insert((e.s, e.o, e.key()), e).is_none() {
                g.add_parallel_edge(e.s, e.o, Some(&e.key()), weight, e.attrs.clone())
                    .unwrap();
            } else {
                g.set_parallel_edge(e.s, e.o, &e.key(), weight, e.attrs.clone())
                    .unwrap();
            }
            g.set_node_attr(e.s, "rank", 1).unwrap();
        }
        let s = g.commit("mixed");
        let attr = |k: &str| format!("<{ATTR}{k}>");
        let pattern = [
            rng.pick(&["?s", "?s", "<urn:a>", "<urn:b>"]).to_string(),
            [
                "?p".to_string(),
                "?p".to_string(),
                "<urn:p>".to_string(),
                "<urn:q>".to_string(),
                REIFIES.to_string(),
                attr("source"),
                attr("tags"),
            ][rng.below(7)]
            .clone(),
            rng.pick(&["?o", "?o", "?o", "<urn:b>", "\"1\"", "\"x\"", TERMS[5]])
                .to_string(),
        ];
        let graph = rng.pick(&["", "", "<urn:g>", "?g"]);
        let id = |t: &str| match t.starts_with("<<") {
            true => t.to_string(),
            false => t.trim_matches(['<', '>']).to_string(),
        };
        // What fits, and whether all of it is RDF.
        let (mut rows, mut rdf_only) = (Vec::new(), true);
        for e in edges.values() {
            let there = match graph {
                "" => e.graph.is_none(),
                "?g" => {
                    rdf_only &= e.graph.is_none_or(Raw::names_a_graph);
                    e.graph.is_some_and(Raw::names_a_graph)
                }
                g => e.graph == Some(&g[1..g.len() - 1]),
            };
            for (triple, is_triple) in e.triples() {
                let mut both = pattern.iter().zip(&triple);
                if !there || !both.all(|(t, x)| t.starts_with('?') || x.as_ref() == Some(&id(t))) {
                    continue;
                }
                rdf_only &= is_triple;
                if is_triple {
                    let bound = pattern
                        .iter()
                        .zip(triple)
                        .filter(|(t, _)| t.starts_with('?'));
                    let mut row: Vec<String> = bound.map(|(_, x)| x.unwrap()).collect();
                    row.extend((graph == "?g").then(|| e.graph.unwrap().to_string()));
                    rows.push(row);
                }
            }
        }
        rows.sort();
        let text = pattern.join(" ");
        let text = match graph {
            "" => text,
            g => format!("GRAPH {g} {{ {text} }}"),
        };
        let shown = || {
            let edges: Vec<_> = edges.iter().map(|(id, e)| (id, &e.attrs)).collect();
            format!("round {round}: {text}\n{edges:#?}\n{rows:?}")
        };
        let run = |q: &str| sparql::query(&s, q, &QueryOptions::default());
        let not_rdf = |e: Error| {
            assert!(matches!(e, Error::InvalidArgument(_)), "{e}: {}", shown());
            assert!(!rdf_only, "{e}: {}", shown());
        };
        // Everything is read for the solutions, whichever variables are asked for, and to count them.
        for projection in ["*", "?s", "?o", "(COUNT(*) AS ?n)", "(SAMPLE(?p) AS ?n)"] {
            match run(&format!("SELECT {projection} {{ {text} }}")) {
                Err(e) => not_rdf(e),
                Ok(r) => {
                    assert!(rdf_only, "{projection}: {}", shown());
                    let r = r.solutions().unwrap();
                    if projection == "*" {
                        let id = |t: &Option<Term>| t.as_ref().unwrap().to_node_id();
                        let id = |t| {
                            Some(id(t)).map(|t| {
                                if t.starts_with("_:r") {
                                    "_:r".into()
                                } else {
                                    t
                                }
                            })
                        };
                        let mut got: Vec<Vec<String>> = r
                            .rows()
                            .iter()
                            .map(|r| r.iter().filter_map(id).collect())
                            .collect();
                        // (The name of the graph is the first variable of the text.)
                        if graph == "?g" {
                            got.iter_mut().for_each(|r| r.rotate_left(1));
                        }
                        got.sort();
                        assert_eq!(got, rows, "{}", shown());
                        solutions += rows.len();
                    } else if projection.starts_with("(COUNT") {
                        let n = r.get(0, "n").unwrap().to_node_id();
                        assert_eq!(
                            n,
                            format!("\"{}\"^^<{XSD_INTEGER}>", rows.len()),
                            "{}",
                            shown()
                        );
                    }
                }
            }
        }
        // `true` needs one solution. Whatever comes after it does not matter.
        for ask in [
            format!("ASK {{ {text} }}"),
            format!("ASK {{ FILTER EXISTS {{ {text} }} }}"),
        ] {
            match run(&ask) {
                Err(e) => not_rdf(e),
                Ok(r) => {
                    assert_eq!(r.boolean(), Some(!rows.is_empty()), "{}", shown());
                    assert!(rdf_only || !rows.is_empty(), "{}", shown());
                    stopped += usize::from(!rdf_only);
                }
            }
        }
        // Nor does an update change anything where its pattern reads something else.
        let mut w = s.branch();
        let insert = format!("INSERT {{ <urn:new> <urn:p> 1 }} WHERE {{ {text} }}");
        match sparql::update(&mut w, &insert, &UpdateOptions::default()) {
            Err(e) => {
                not_rdf(e);
                assert!(!w.has_uncommitted_edits());
                errors += 1;
            }
            Ok(stats) => {
                assert!(rdf_only, "{}", shown());
                assert_eq!(stats.inserted, usize::from(!rows.is_empty()), "{}", shown());
            }
        }
    }
    assert!(
        errors > 150 && solutions > 800 && stopped > 80,
        "{errors} {solutions} {stopped}"
    );
}

/// A snapshot of parallel edges `[s, key, o]`, whatever they are.
fn snapshot_of<'e>(edges: impl IntoIterator<Item = &'e [&'e str; 3]>) -> Snapshot {
    let mut g = Graph::new_multi(true);
    for [s, key, o] in edges {
        for n in [s, o] {
            if !g.has_node(n) {
                g.add_node(n).unwrap();
            }
        }
        g.add_parallel_edge(s, o, Some(key), 1, Vec::<(&str, Value)>::new())
            .unwrap();
    }
    g.commit("edges")
}

/// Keys of parallel edges: some of triples, and some of other edges. Terms have the text of some of the others.
const KEYS: [&str; 6] = [
    "urn:p",
    "urn:q",
    "urn:p urn:g",
    "urn:q urn:g",
    "urn:p urn:h",
    "urn:p _:x",
];
const NO_KEYS: [&str; 10] = [
    "knows",
    "\"1\"",
    "_:x",
    TERMS[5],
    "urn:q ",
    "urn:p bad",
    "urn:p \"1\"",
    "\"1\" urn:g",
    "_:x urn:g",
    "",
];

/// The graphs that a pattern reads.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reads {
    Default,
    /// `GRAPH <...>`, or `GRAPH ?g` inside an `EXISTS` that gives `?g` a value.
    One(&'static str),
    /// `GRAPH ?g`. The value, if there is one, comes from the other side of a join.
    Each(Option<&'static str>),
    /// The merge of the graphs of `FROM` clauses.
    From(&'static [&'static str]),
}

/// The triples `[s, p, o, graph]` with the terms `given` among the parallel edges `[s, key, o]`, by
/// looking at all of them, and whether each edge that a pattern with the terms `asked` fits is a triple.
fn look_at_all_edges(
    edges: &BTreeSet<[&'static str; 3]>,
    given: [Option<&str>; 3],
    asked: [Option<&str>; 3],
    reads: Reads,
) -> (Vec<[String; 4]>, bool) {
    let is_iri = |id: &str| id.starts_with("urn:") && !id.contains(' ');
    let is_name = |id: &str| is_iri(id) || id == "_:x";
    let (mut rows, mut rdf_only) = (Vec::new(), true);
    for &[s, key, o] in edges {
        let (p, graph) = key
            .split_once(' ')
            .map_or((key, None), |(p, g)| (p, Some(g)));
        let there = match reads {
            Reads::Default => graph.is_none(),
            Reads::One(name) => is_name(name) && graph == Some(name),
            Reads::Each(_) => {
                rdf_only &= graph.is_none_or(is_name);
                graph.is_some_and(is_name)
            }
            Reads::From(names) => graph.is_some_and(|g| names.contains(&g)),
        };
        // The text of a term that is no predicate says nothing about a key.
        let fits = |[s2, p2, o2]: [Option<&str>; 3]| {
            let of_ends = s2.is_none_or(|t| t == s) && o2.is_none_or(|t| t == o);
            of_ends && p2.is_none_or(|t| is_iri(t) && t == p)
        };
        rdf_only &= !(there && fits(asked)) || is_iri(p) && is_name(s);
        if !there || !fits(given) {
            continue;
        }
        let graph = match reads {
            Reads::Each(None) => graph.unwrap(),
            Reads::Each(Some(name)) if graph != Some(name) => continue,
            Reads::Each(Some(name)) => name,
            _ => "",
        };
        rows.push([s, p, o, graph].map(str::to_string));
    }
    rows.sort();
    if let Reads::From(_) = reads {
        rows.dedup();
    }
    (rows, rdf_only)
}

#[test]
fn a_term_finds_the_same_triples_wherever_it_comes_from() {
    let mut rng = Rng(547);
    let (mut solutions, mut errors, mut nothing) = (0, 0, 0);
    for round in 0..3_000 {
        let names = ["urn:g", "urn:h", "_:x", "\"1\"", TERMS[5]];
        let reads = match rng.below(8) {
            0 | 1 => Reads::Default,
            2 => Reads::One("urn:g"),
            3 => Reads::Each(None),
            4 => Reads::Each(Some(names[rng.below(5)])),
            5 => Reads::From(&["urn:g"]),
            6 => Reads::From(&["urn:g", "urn:h"]),
            _ => Reads::From(&["urn:g", "urn:h", "urn:nothing"]),
        };
        // (A merge renames blank nodes that its graphs share.)
        let blank = !matches!(reads, Reads::From(names) if names.len() > 1);
        let mut edges: BTreeSet<[&'static str; 3]> = BTreeSet::new();
        for _ in 0..1 + rng.below(12) {
            let s = match rng.below(30) {
                0 => "\"1\"",
                n if n < 10 && blank => "_:x",
                n => ["urn:a", "urn:b"][n % 2],
            };
            let key = match rng.below(12) {
                0 => NO_KEYS[rng.below(10)],
                _ => KEYS[rng.below(6)],
            };
            let o = TERMS[rng.below(6)];
            edges.insert([s, key, if o == "_:x" && !blank { "urn:a" } else { o }]);
        }
        let s = snapshot_of(&edges);
        let predicates = ["urn:p", "urn:q", "\"1\"", "_:x", TERMS[5], "urn:none"];
        let mut given = [
            ["urn:a", "urn:b", "_:x", "\"1\""][rng.below(4)],
            predicates[rng.below(6)],
            TERMS[rng.below(6)],
        ]
        .map(|t| (rng.below(2) == 0).then_some(t));
        if !blank {
            // (Nor does a merge have a blank node that a parameter names.)
            given = given.map(|t| t.filter(|t| *t != "_:x"));
        }

        // Each term is in the pattern, in a solution before it, or a parameter.
        let written = |t: &str| match t.starts_with(['"', '<']) {
            true => t.to_string(),
            false => format!("<{t}>"),
        };
        let mut before = String::new();
        let mut bindings = QueryOptions::default().bindings;
        let mut give = |rng: &mut Rng, var: &str, t: &str, constant: bool| -> String {
            match rng.below(4) {
                0 if constant => return written(t),
                0 | 1 if !t.starts_with("_:") => {
                    before += &format!("VALUES ?{var} {{ {} }} ", written(t))
                }
                2 if !t.starts_with("_:") => before += &format!("BIND({} AS ?{var}) ", written(t)),
                _ => bindings.push((var.into(), Term::from_node_id(t).unwrap())),
            }
            format!("?{var}")
        };
        let mut pattern = ["s", "p", "o"].map(|var| format!("?{var}"));
        let mut asked = given;
        for (i, var) in ["s", "p", "o"].into_iter().enumerate() {
            if let Some(t) = given[i] {
                let iri = !t.starts_with(['_', '"', '<']);
                let constant = iri || i == 2 && !t.starts_with('_');
                pattern[i] = give(&mut rng, var, t, constant);
                // A solution goes on in a basic graph pattern, and is joined to a `GRAPH`.
                let of_graph = matches!(reads, Reads::One(_) | Reads::Each(_));
                asked[i] = asked[i].filter(|_| !of_graph || !pattern[i].starts_with('?'));
            }
        }
        let text = pattern.join(" ");
        let (text, from) = match reads {
            Reads::Default => (text, String::new()),
            Reads::One(name) => (format!("GRAPH <{name}> {{ {text} }}"), String::new()),
            Reads::Each(name) => {
                if let Some(name) = name {
                    give(&mut rng, "g", name, false);
                }
                (format!("GRAPH ?g {{ {text} }}"), String::new())
            }
            Reads::From(names) => {
                let from = names.iter().map(|g| format!("FROM <{g}> "));
                (text, from.collect())
            }
        };
        let options = QueryOptions {
            bindings: bindings.clone(),
            ..QueryOptions::default()
        };
        let query = format!("SELECT * {from}{{ {before}{text} }}");
        let shown = || format!("round {round}: {query}\n{bindings:?}\n{edges:#?}");

        let (rows, rdf_only) = look_at_all_edges(&edges, given, asked, reads);
        match sparql::query(&s, &query, &options) {
            Err(e) => {
                assert!(matches!(e, Error::InvalidArgument(_)), "{e}: {}", shown());
                assert!(!rdf_only, "{e}: {}", shown());
                errors += 1;
            }
            Ok(r) => {
                assert!(rdf_only, "{}", shown());
                let r = r.solutions().unwrap();
                let mut got: Vec<[String; 4]> = (0..r.len())
                    .map(|i| {
                        ["s", "p", "o", "g"].map(|var| {
                            let at = ["s", "p", "o"].iter().position(|v| *v == var);
                            match r.get(i, var) {
                                Some(t) => t.to_node_id(),
                                None => at.map_or("", |at| given[at].unwrap()).to_string(),
                            }
                        })
                    })
                    .collect();
                got.sort();
                assert_eq!(got, rows, "{}", shown());
                solutions += rows.len();
                nothing += usize::from(rows.is_empty() && given[1].is_some());
            }
        }

        // Nor does an update write anything because of an edge that is no triple.
        if from.is_empty() && bindings.is_empty() {
            let mut w = s.branch();
            let insert = format!("INSERT {{ <urn:new> <urn:p> 1 }} WHERE {{ {before}{text} }}");
            match sparql::update(&mut w, &insert, &UpdateOptions::default()) {
                Err(e) => assert!(!rdf_only, "{insert}: {e}: {}", shown()),
                Ok(stats) => {
                    let written = usize::from(!rows.is_empty());
                    assert_eq!(stats.inserted, written, "{insert}: {}", shown());
                }
            }
        }

        // `EXISTS` gives its terms to the pattern, the name of a graph included.
        let reads = match reads {
            Reads::Each(Some(name)) => Reads::One(name),
            other => other,
        };
        let (rows, rdf_only) = look_at_all_edges(&edges, given, given, reads);
        let ask = format!("ASK {from}{{ {before}FILTER EXISTS {{ {text} }} }}");
        match sparql::query(&s, &ask, &options) {
            Err(e) => assert!(!rdf_only, "{ask}: {e}: {}", shown()),
            Ok(r) => {
                assert_eq!(r.boolean(), Some(!rows.is_empty()), "{ask}: {}", shown());
                assert!(rdf_only || !rows.is_empty(), "{ask}: {}", shown());
            }
        }
    }
    assert!(
        solutions > 1_000 && errors > 250 && nothing > 700,
        "{solutions} {errors} {nothing}"
    );
}

/// The values of the variables in every solution, in order.
fn rows_of(r: QueryResult) -> Vec<Vec<Option<String>>> {
    let r = r.solutions().unwrap();
    let row = |row: &[Option<Term>]| {
        row.iter()
            .map(|t| t.as_ref().map(Term::to_node_id))
            .collect()
    };
    r.rows().iter().map(|r| row(r)).collect()
}

/// Every form of a pattern and of a path, with each choice of given ends, in every kind of graph: one
/// answer comes from the first edge, and edges that are no triples come after it.
#[test]
fn what_comes_after_the_answer_can_be_anything() {
    // From `:a`, to `:c` and by every predicate, a triple comes first and an edge that is none later.
    let triples = [
        ["urn:a", "urn:p", "urn:b"],
        ["urn:a", "urn:p", "urn:c"],
        ["urn:b", "urn:p", "urn:c"],
        ["urn:a", "urn:q", "urn:c"],
        ["urn:c", "urn:q", "urn:d"],
    ];
    let others = [
        ["urn:a", "zzz", "urn:c"],
        ["urn:a", "urn:p", "zzz"],
        ["urn:b", "urn:p", "zzz"],
        ["urn:c", "urn:q", "zzz"],
        ["zzz", "urn:p", "urn:c"],
        ["zzz", "urn:p", "urn:b"],
        ["zzz", "urn:q", "urn:c"],
    ];
    // What is between the ends, whether it is asked for every edge between two given nodes (a path is done
    // when it has come to the second one), and whether a path between two variables reads all of its first
    // steps before it starts.
    let forms = [
        ("<urn:p>", false, false),
        ("?p", true, false),
        ("!<urn:x>", true, false),
        ("!(<urn:x>|^<urn:y>)", true, false),
        ("<urn:p>?", false, true),
        ("<urn:p>*", false, true),
        ("<urn:p>+", false, true),
        ("(<urn:p>+)?", false, true),
        ("(<urn:p>+)+", false, true),
        ("(<urn:p>?)+", false, true),
        ("(<urn:x>|<urn:p>)+", false, true),
        ("(<urn:p>|^<urn:q>)?", false, true),
        ("(<urn:p>/<urn:q>?)+", false, true),
        ("(<urn:x>?/<urn:p>)?", false, true),
        ("(<urn:p>/<urn:p>)?", false, true),
        ("(<urn:p>/<urn:p>)+", false, true),
        ("(<urn:p>?/<urn:q>?)*", false, true),
        ("(!<urn:x>)?", false, true),
        ("(!<urn:x>)+", false, true),
        ("(^(^<urn:p>/^<urn:p>))+", false, true),
    ];
    // Where the edges are, and where a pattern looks for them. The blank node is in two graphs, so their
    // merge renames it.
    let places = [
        ("", "", "@", None),
        (" urn:g", "", "GRAPH <urn:g> { @ }", None),
        (" urn:g", "", "GRAPH ?g { @ }", None),
        (" urn:g", "FROM <urn:g>", "@", None),
        (" urn:g", "FROM <urn:g> FROM <urn:h>", "@", None),
        (" urn:g", "FROM <urn:g> FROM <urn:h>", "@", Some("_:x")),
    ];
    let (mut stopped, mut failed) = (0, 0);
    for (graph, from, place, shared) in places {
        let keys = ["urn:p", "urn:q", "zzz"].map(|p| format!("{p}{graph}"));
        let in_graph = |edges: &[[&'static str; 3]]| -> Vec<[String; 3]> {
            let key = |p: &str| keys.iter().find(|k| k.starts_with(p)).unwrap().clone();
            let edges = edges.iter();
            edges
                .map(|[s, p, o]| [s.to_string(), key(p), o.to_string()])
                .collect()
        };
        let blank = shared.into_iter().flat_map(|x| {
            ["urn:r urn:g", "urn:r urn:h"].map(|key| [x, key, x].map(str::to_string))
        });
        let clean: Vec<[String; 3]> = in_graph(&triples).into_iter().chain(blank).collect();
        let mixed: Vec<[String; 3]> = clean.iter().cloned().chain(in_graph(&others)).collect();
        let [clean, mixed] = [clean, mixed].map(|edges| {
            let edges: Vec<[&str; 3]> = edges.iter().map(|e| e.each_ref().map(|t| &**t)).collect();
            snapshot_of(&edges)
        });
        for (form, between, starts_read) in forms {
            for (s, o) in [
                ("<urn:a>", "?o"),
                ("?s", "<urn:c>"),
                ("<urn:a>", "<urn:c>"),
                ("?s", "?o"),
            ] {
                let pattern = place.replace('@', &format!("{s} {form} {o}"));
                let what = format!("{from} {pattern}, {shared:?}");
                let run = |s: &Snapshot, q: &str| sparql::query(s, q, &QueryOptions::default());
                let all = format!("SELECT * {from} {{ {pattern} }}");
                let expected = rows_of(run(&clean, &all).unwrap());
                let Some(first) = expected.first() else {
                    assert!(!s.starts_with('?') && !o.starts_with('?'), "{what}");
                    continue;
                };
                // All answers need all edges that fit.
                let given = !s.starts_with('?') && !o.starts_with('?');
                match run(&mixed, &all) {
                    Ok(r) => {
                        assert!(given && !between, "{what}");
                        assert_eq!(rows_of(r), expected, "{what}");
                    }
                    Err(e) => {
                        assert!(matches!(e, Error::InvalidArgument(_)), "{what}: {e}");
                        assert!(!given || between || form.contains('+'), "{what}: {e}");
                        failed += 1;
                    }
                }
                let one = run(&mixed, &format!("{all} LIMIT 1"));
                let asks = [
                    format!("ASK {from} {{ {pattern} }}"),
                    format!("ASK {from} {{ FILTER EXISTS {{ {pattern} }} }}"),
                    format!("ASK {from} {{ FILTER NOT EXISTS {{ {pattern} }} }}"),
                ];
                let asks = asks.map(|ask| run(&mixed, &ask).map(|r| r.boolean().unwrap()));
                if starts_read && s == "?s" && o == "?o" {
                    // (This is documented.)
                    assert!(one.is_err() && asks.iter().all(Result::is_err), "{what}");
                    continue;
                }
                match one {
                    Ok(r) => assert_eq!(rows_of(r), std::slice::from_ref(first), "{what}"),
                    Err(e) => panic!("{what}: {e}"),
                }
                assert_eq!(
                    asks.map(|r| r.ok()),
                    [true, true, false].map(Some),
                    "{what}"
                );
                stopped += 1;
            }
        }
    }
    assert!(stopped > 350 && failed > 300, "{stopped} {failed}");
}

/// A path of a query.
#[derive(Clone, Debug)]
enum Steps {
    Link(&'static str),
    /// `!(a|^b)`, with the forward and the inverse predicates.
    Not(Vec<&'static str>, Vec<&'static str>),
    Inverse(Box<Steps>),
    Sequence(Vec<Steps>),
    Alternative(Vec<Steps>),
    ZeroOrOne(Box<Steps>),
    ZeroOrMore(Box<Steps>),
    OneOrMore(Box<Steps>),
}

impl Steps {
    /// One of the operators that an algebra keeps as a path, whatever is in it.
    fn random(rng: &mut Rng) -> Steps {
        let inner = |rng: &mut Rng| Box::new(Steps::inner(rng, 2));
        match rng.below(7) {
            0 | 1 => Steps::ZeroOrOne(inner(rng)),
            2 | 3 => Steps::ZeroOrMore(inner(rng)),
            4 | 5 => Steps::OneOrMore(inner(rng)),
            _ => Steps::not(rng),
        }
    }

    fn not(rng: &mut Rng) -> Steps {
        let some = |rng: &mut Rng| -> Vec<&'static str> {
            ["urn:p", "urn:q", "urn:x"]
                .into_iter()
                .filter(|_| rng.below(3) == 0)
                .collect()
        };
        Steps::Not(some(rng), some(rng))
    }

    fn inner(rng: &mut Rng, depth: usize) -> Steps {
        let several = |rng: &mut Rng| -> Vec<Steps> {
            (0..2 + rng.below(2))
                .map(|_| Steps::inner(rng, depth - 1))
                .collect()
        };
        match if depth == 0 {
            rng.below(3)
        } else {
            rng.below(12)
        } {
            0 | 1 => Steps::Link("urn:p"),
            2 => Steps::Link("urn:q"),
            3 => Steps::Inverse(Box::new(Steps::inner(rng, depth - 1))),
            4..=6 => Steps::Sequence(several(rng)),
            7 | 8 => Steps::Alternative(several(rng)),
            9 | 10 => Steps::random(rng),
            _ => Steps::not(rng),
        }
    }

    fn text(&self) -> String {
        let all = |items: &[Steps], by: &str| -> String {
            items.iter().map(Steps::text).collect::<Vec<_>>().join(by)
        };
        match self {
            Steps::Link(p) => format!("<{p}>"),
            Steps::Not(forward, inverse) => {
                let forward = forward.iter().map(|p| format!("<{p}>"));
                let inverse = inverse.iter().map(|p| format!("^<{p}>"));
                let of = forward.chain(inverse).collect::<Vec<_>>();
                format!("!({})", of.join("|"))
            }
            Steps::Inverse(p) => format!("^({})", p.text()),
            Steps::Sequence(items) => format!("({})", all(items, "/")),
            Steps::Alternative(items) => format!("({})", all(items, "|")),
            Steps::ZeroOrOne(p) => format!("({})?", p.text()),
            Steps::ZeroOrMore(p) => format!("({})*", p.text()),
            Steps::OneOrMore(p) => format!("({})+", p.text()),
        }
    }

    fn may_be_empty(&self) -> bool {
        match self {
            Steps::Link(_) | Steps::Not(..) => false,
            Steps::Inverse(p) | Steps::OneOrMore(p) => p.may_be_empty(),
            Steps::ZeroOrOne(_) | Steps::ZeroOrMore(_) => true,
            Steps::Sequence(items) => items.iter().all(Steps::may_be_empty),
            Steps::Alternative(items) => items.iter().any(Steps::may_be_empty),
        }
    }
}

/// Why somebody stops reading.
#[derive(Debug, PartialEq)]
enum Stop {
    /// There are as many answers as were asked for.
    Enough,
    /// The next edge that fits is no triple.
    NoTriple,
}

type Read = Result<(), Stop>;

/// The parallel edges `[s, key, o]` of the default graph. It gives what fits to a function, each edge
/// and each node as soon as it is there, and the function says when it is enough: so it is known which
/// edges nobody can do without.
struct Reader(Vec<[&'static str; 3]>);

type Give<'f> = &'f mut dyn FnMut(&'static str) -> Read;

impl Reader {
    /// The triples with the terms that are given. The edges of a node come in the order of the nodes at the
    /// other end, then of the keys; if no end is given, the order of the keys comes first.
    fn scan(&self, given: [Option<&str>; 3], f: &mut dyn FnMut([&'static str; 3]) -> Read) -> Read {
        let fits = |e: &&[&'static str; 3]| {
            given
                .iter()
                .zip(*e)
                .all(|(given, term)| given.is_none_or(|given| given == *term))
        };
        let mut edges: Vec<_> = self.0.iter().filter(fits).copied().collect();
        edges.sort_by_key(|&[s, key, o]| match given {
            [None, _, None] => [key, s, o],
            _ => [s, o, key],
        });
        let is_iri = |t: &str| t.starts_with("urn:");
        edges.into_iter().try_for_each(|e| match e {
            [s, p, o] if is_iri(s) && is_iri(p) && (is_iri(o) || o.starts_with('"')) => f(e),
            _ => Err(Stop::NoTriple),
        })
    }

    /// Whether a node is in the graph: its first edge tells.
    fn has(&self, node: &str) -> Result<bool, Stop> {
        for given in [[Some(node), None, None], [None, None, Some(node)]] {
            match self.scan(given, &mut |_| Err(Stop::Enough)) {
                Err(Stop::Enough) => return Ok(true),
                other => other?,
            }
        }
        Ok(false)
    }

    /// The nodes at the other end of a path from `node`, or those from which it leads there if it is not
    /// `forward`; some can come again. If only `target` matters, others can be missing.
    fn ends(
        &self,
        node: &'static str,
        path: &Steps,
        forward: bool,
        target: Option<&'static str>,
        f: Give<'_>,
    ) -> Read {
        let not = |except: &[&str], forward: bool, f: Give<'_>| {
            let (s, o) = if forward {
                (Some(node), target)
            } else {
                (target, Some(node))
            };
            self.scan([s, None, o], &mut |[s, p, o]| match except.contains(&p) {
                true => Ok(()),
                false => f(if forward { o } else { s }),
            })
        };
        match path {
            Steps::Link(p) => {
                let (s, o) = if forward {
                    (Some(node), target)
                } else {
                    (target, Some(node))
                };
                self.scan([s, Some(p), o], &mut |[s, _, o]| {
                    f(if forward { o } else { s })
                })
            }
            Steps::Not(ahead, back) => {
                if !ahead.is_empty() || back.is_empty() {
                    not(ahead, forward, f)?;
                }
                if !back.is_empty() {
                    not(back, !forward, f)?;
                }
                Ok(())
            }
            Steps::Inverse(p) => self.ends(node, p, !forward, target, f),
            Steps::Alternative(items) => items
                .iter()
                .try_for_each(|p| self.ends(node, p, forward, target, f)),
            Steps::ZeroOrOne(p) => {
                f(node)?;
                self.ends(node, p, forward, target, f)
            }
            Steps::ZeroOrMore(p) | Steps::OneOrMore(p) => {
                let mut reached = BTreeSet::new();
                if let Steps::ZeroOrMore(_) = path {
                    reached.insert(node);
                    f(node)?;
                }
                let mut queue = std::collections::VecDeque::from([node]);
                while let Some(from) = queue.pop_front() {
                    self.ends(from, p, forward, None, &mut |end| {
                        if !reached.insert(end) {
                            return Ok(());
                        }
                        if end != node {
                            queue.push_back(end);
                        }
                        f(end)
                    })?;
                }
                Ok(())
            }
            Steps::Sequence(items) => {
                let mut items: Vec<&Steps> = items.iter().collect();
                if !forward {
                    items.reverse();
                }
                let mut followed = vec![BTreeSet::new(); items.len()];
                self.follow(node, &items, forward, target, &mut followed, &mut |end| {
                    // A term gets nowhere if the graph does not have it.
                    if end == node && path.may_be_empty() && !self.has(node)? {
                        return Ok(());
                    }
                    f(end)
                })
            }
        }
    }

    /// The items of a sequence, each from every node that those before lead to.
    fn follow(
        &self,
        node: &'static str,
        items: &[&Steps],
        forward: bool,
        target: Option<&'static str>,
        followed: &mut [BTreeSet<&'static str>],
        f: Give<'_>,
    ) -> Read {
        let [item, rest @ ..] = items else {
            return f(node);
        };
        let (here, later) = followed.split_first_mut().unwrap();
        let target_here = target.filter(|_| rest.is_empty());
        self.ends(node, item, forward, target_here, &mut |end| {
            if !rest.is_empty() && !here.insert(end) {
                return Ok(());
            }
            self.follow(end, rest, forward, target, later, f)
        })
    }
}

#[test]
fn a_limit_reads_the_edges_that_its_answers_need() {
    let mut rng = Rng(544);
    let nodes = ["urn:a", "urn:b", "urn:c", "urn:d", "\"1\""];
    let (mut stopped, mut failed, mut whole) = (0, 0, 0);
    for round in 0..3_000 {
        let mut edges: BTreeSet<[&'static str; 3]> = BTreeSet::new();
        for _ in 0..2 + rng.below(9) {
            let odd = |rng: &mut Rng, odd: &'static str| (rng.below(12) == 0).then_some(odd);
            edges.insert([
                odd(&mut rng, "zzz").unwrap_or_else(|| nodes[rng.below(4)]),
                odd(&mut rng, "aaa")
                    .or_else(|| odd(&mut rng, "zzz"))
                    .unwrap_or_else(|| rng.pick(&["urn:p", "urn:p", "urn:q"])),
                odd(&mut rng, "aaa").unwrap_or_else(|| nodes[rng.below(5)]),
            ]);
        }
        let s = snapshot_of(&edges);
        let reader = Reader(edges.iter().copied().collect());

        // A triple pattern, or a path from a node, to one, or between two.
        let ends = [(); 2].map(|()| nodes[rng.below(4)]);
        let given = match rng.below(5) {
            0 | 1 => [Some(ends[0]), None],
            2 | 3 => [None, Some(ends[1])],
            _ => ends.map(Some),
        };
        let path = Steps::random(&mut rng);
        let predicate = [None, Some("urn:p"), Some("urn:q")][rng.below(3)];
        let is_path = rng.below(4) > 0;
        // (Two variables match a node to itself only if the graph has it, and terms always do.)
        let variable = is_path && rng.below(4) == 0;
        let term = |t: Option<&str>, var: &str| match t {
            Some(t) if !variable => format!("<{t}>"),
            _ => format!("?{var}"),
        };
        let between = match (is_path, predicate) {
            (true, _) => path.text(),
            (false, Some(p)) => format!("<{p}>"),
            (false, None) => "?p".to_string(),
        };
        let mut pattern = format!("{} {between} {}", term(given[0], "s"), term(given[1], "o"));
        if variable {
            for (var, t) in ["s", "o"].iter().zip(given) {
                if let Some(t) = t {
                    pattern = format!("VALUES ?{var} {{ <{t}> }} {pattern}");
                }
            }
        }

        // The first `most` answers, as the reader finds them.
        let first = |most: usize| -> Option<Vec<[&'static str; 3]>> {
            let mut out = Vec::new();
            let mut answer = |row: [&'static str; 3]| {
                out.push(row);
                if out.len() == most {
                    Err(Stop::Enough)
                } else {
                    Ok(())
                }
            };
            let read = if !is_path {
                reader.scan([given[0], predicate, given[1]], &mut answer)
            } else {
                let (from, forward) = match given {
                    [Some(s), _] => (s, true),
                    [None, o] => (o.unwrap(), false),
                };
                let target = given[1].filter(|_| forward);
                // A negated set looks for the two directions one after the other.
                let parts = match &path {
                    Steps::Not(ahead, back) if !ahead.is_empty() && !back.is_empty() => vec![
                        Steps::Not(ahead.clone(), Vec::new()),
                        Steps::Not(Vec::new(), back.clone()),
                    ],
                    path => vec![path.clone()],
                };
                parts.iter().try_for_each(|path| {
                    let mut seen = BTreeSet::new();
                    let done = &mut false;
                    let read = reader.ends(from, path, forward, target, &mut |end| {
                        if target.is_some_and(|t| t != end) || !seen.insert(end) {
                            return Ok(());
                        }
                        let itself = variable && end == from && path.may_be_empty();
                        if !itself || reader.has(from)? {
                            answer(if forward {
                                [from, "", end]
                            } else {
                                [end, "", from]
                            })?;
                        }
                        // There is one path of a kind between two nodes.
                        *done = target.is_some() && !matches!(path, Steps::Not(..));
                        if *done { Err(Stop::Enough) } else { Ok(()) }
                    });
                    if *done { Ok(()) } else { read }
                })
            };
            (read != Err(Stop::NoTriple)).then_some(out)
        };
        let run = |tail: &str| -> Option<Vec<[String; 3]>> {
            let q = format!("SELECT * {{ {pattern} }}{tail}");
            let r = match sparql::query(&s, &q, &QueryOptions::default()) {
                Err(Error::InvalidArgument(_)) => return None,
                r => r.unwrap_or_else(|e| panic!("{e}: {q}")),
            };
            let r = r.solutions().unwrap();
            let p = predicate.filter(|_| !is_path);
            let row = |i| {
                [("s", given[0]), ("p", p), ("o", given[1])].map(|(var, given)| {
                    match r.get(i, var) {
                        Some(t) => t.to_node_id(),
                        None => given.unwrap_or("").to_string(),
                    }
                })
            };
            Some((0..r.len()).map(row).collect())
        };
        let shown = |k: usize| format!("round {round}, {k}: {pattern}\n{edges:#?}");
        let mut k = 1;
        loop {
            let expected = first(k);
            let expected: Option<Vec<_>> =
                expected.map(|rows| rows.iter().map(|row| row.map(str::to_string)).collect());
            assert_eq!(run(&format!(" LIMIT {k}")), expected, "{}", shown(k));
            // An `ASK` and an `EXISTS` need one answer.
            if k == 1 {
                for ask in [
                    format!("ASK {{ {pattern} }}"),
                    format!("ASK {{ VALUES ?z {{ 1 }} FILTER EXISTS {{ {pattern} }} }}"),
                ] {
                    let r = sparql::query(&s, &ask, &QueryOptions::default());
                    let r = r.ok().map(|r| r.boolean().unwrap());
                    let expected = expected.as_ref().map(|rows| !rows.is_empty());
                    assert_eq!(r, expected, "{ask}: {}", shown(k));
                }
            }
            match expected {
                None => {
                    failed += 1;
                    assert!(run("").is_none(), "{}", shown(k));
                    break;
                }
                Some(rows) if rows.len() < k => {
                    whole += 1;
                    assert_eq!(run(""), Some(rows), "{}", shown(k));
                    break;
                }
                // (An answer although not all of them can be read.)
                Some(_) => stopped += usize::from(run("").is_none()),
            }
            k += 1;
        }
    }
    assert!(
        stopped > 300 && failed > 300 && whole > 1_000,
        "{stopped} {failed} {whole}"
    );
}

#[test]
fn whatever_reads_an_edge_that_is_no_triple_fails() {
    // An edge, and which of the operations below read it.
    let cases: [(&str, [&str; 3], &str); 7] = [
        (
            "a subject that is no term",
            ["bad id", "urn:b", "urn:p"],
            "acdef  ijk ",
        ),
        (
            "a literal as the subject",
            ["\"1\"", "urn:b", "urn:p"],
            "acdef  ijk ",
        ),
        (
            "a triple term as the subject",
            [TERMS[5], "urn:b", "urn:p"],
            "acdef  ijk ",
        ),
        (
            "an object that is no term",
            ["urn:a", "bad id", "urn:p"],
            "abc ef hijk ",
        ),
        (
            "a key that is no predicate",
            ["urn:a", "urn:b", "knows"],
            "ab  e  hijk ",
        ),
        (
            "a name that no graph has",
            ["urn:a", "urn:b", "urn:p bad"],
            "      g  jkl",
        ),
        (
            "a literal as the name",
            ["urn:a", "urn:b", "urn:p \"1\""],
            "      g  jkl",
        ),
    ];
    let operations = [
        ("a", "SELECT * { ?s ?p ?o }"),
        ("b", "SELECT * { <urn:a> ?p ?o }"),
        ("c", "SELECT ?x { ?s <urn:p>/<urn:p> ?x }"),
        ("d", "SELECT * { ?s <urn:q>*/<urn:p> <urn:b> }"),
        ("e", "SELECT * { ?s <urn:q>* ?o }"),
        ("f", "ASK { ?s ^<urn:p>+ ?o FILTER(false) }"),
        ("g", "SELECT ?g { GRAPH ?g {} }"),
        ("h", "DESCRIBE <urn:a>"),
        ("i", "CLEAR DEFAULT"),
        ("j", "CLEAR ALL"),
        ("k", "MOVE DEFAULT TO <urn:g> ; DROP NAMED"),
        ("l", "DROP NAMED"),
    ];
    for (what, [s, o, key], readers) in cases {
        let mut g = Graph::new_multi(true);
        for n in BTreeSet::from([s, o]) {
            g.add_node(n).unwrap();
        }
        g.add_parallel_edge(s, o, Some(key), 1, Vec::<(&str, Value)>::new())
            .unwrap();
        let v = g.commit(what);
        for (name, text) in operations {
            let result = if text.contains(['?', '{']) || text.starts_with("DESCRIBE") {
                sparql::query(&v, text, &QueryOptions::default()).map(drop)
            } else {
                let mut w = v.branch();
                let result = sparql::update(&mut w, text, &UpdateOptions::default());
                assert_eq!(
                    w.commit("").content_digest(),
                    v.content_digest(),
                    "{what}: {text}"
                );
                result.map(drop)
            };
            match result {
                Err(Error::InvalidArgument(_)) if readers.contains(name) => {}
                Ok(()) if !readers.contains(name) => {}
                other => panic!("{what}: {text}: {other:?}"),
            }
        }
    }
}

#[test]
fn errors_name_their_cause() {
    let s = parse(
        "<http://example.org/a> <http://example.org/p> \"x\" .",
        Format::NTriples,
    );
    let q = |text: &str| sparql::query(&s, text, &QueryOptions::default());
    match q("SELECT * { ?s ?p }") {
        Err(Error::QuerySyntax { position, .. }) => assert_eq!(position, 17),
        other => panic!("{other:?}"),
    }
    assert!(q("SELECT * { SERVICE <http://example.org/sparql> { ?s ?p ?o } }").is_err());
    assert!(q("SELECT * { SERVICE SILENT <http://example.org/sparql> { ?s ?p ?o } }").is_ok());
    // Also where no solution gets to it.
    for text in [
        "SELECT * { ?s <http://example.org/none> ?o SERVICE ?s { ?s ?p ?x } }",
        "ASK { ?s ?p ?o FILTER NOT EXISTS { SERVICE ?s { ?s ?p ?x } } }",
        "SELECT * { SERVICE ?s { ?s ?p ?x } } LIMIT 0",
    ] {
        match q(text) {
            Err(Error::InvalidArgument(m)) => assert!(m.contains("SERVICE ?s"), "{m}"),
            other => panic!("{text}: {other:?}"),
        }
    }
    let limited = QueryOptions {
        max_solutions: Some(10),
        ..Default::default()
    };
    let e = sparql::query(
        &s,
        "SELECT * { VALUES ?x { 1 2 3 4 } VALUES ?y { 1 2 3 4 } }",
        &limited,
    );
    assert!(matches!(e, Err(Error::LimitExceeded(_))), "{e:?}");
    let mut simple = Graph::directed();
    simple.add_node("a").unwrap();
    assert!(matches!(
        sparql::query(&simple.commit(""), "ASK {}", &QueryOptions::default()),
        Err(Error::RequiresMultigraph)
    ));
    assert!(Query::parse("SELECT ?x { BIND(1 AS ?x) BIND(2 AS ?x) }", None).is_err());
    assert!(Query::parse("SELECT ?o { ?s ?p ?o } GROUP BY ?s", None).is_err());
    assert!(Update::parse("LOAD <http://example.org/x>", None).is_ok());
    let mut g = s.branch();
    assert!(
        sparql::update(
            &mut g,
            "LOAD <http://example.org/x>",
            &UpdateOptions::default()
        )
        .is_err()
    );
    assert!(
        sparql::update(
            &mut g,
            "LOAD SILENT <http://example.org/x>",
            &UpdateOptions::default()
        )
        .is_ok()
    );
}

/// Runs `f` on a thread with the stack of a WebAssembly instance, 1 MiB. A build without
/// optimizations, whose stack frames are several times larger, must do with it too.
fn on_a_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    small_stack(1).spawn(f).unwrap().join().unwrap()
}

/// Texts that nest one construct: what comes before, what opens a level, the innermost part,
/// what closes a level and what comes after; the levels before the repeated part, and those
/// that one repetition adds.
const NESTED: &[(&str, &str, &str, &str, &str, usize, usize)] = &[
    ("SELECT * ", "{", "", "}", "", 0, 1),
    ("SELECT * { ", "{ ", "", " } UNION {}", " }", 1, 1),
    ("SELECT * { ", "OPTIONAL { ", "", " }", " }", 1, 1),
    ("SELECT * { ", "MINUS { ", "", " }", " }", 1, 1),
    ("SELECT * { ", "GRAPH ?g { ", "", " }", " }", 1, 1),
    (
        "SELECT * { ",
        "{ SELECT ?x { ",
        "VALUES ?x { 1 }",
        " } }",
        " }",
        1,
        2,
    ),
    (
        "SELECT * { ",
        "{ SELECT DISTINCT ?x { ",
        "VALUES ?x { 1 }",
        " } GROUP BY ?x HAVING (COUNT(*) > 0) ORDER BY SUM(?x) LIMIT 1 }",
        " }",
        1,
        2,
    ),
    ("SELECT * { ", "FILTER EXISTS { ", "", " }", " }", 1, 1),
    (
        "SELECT * { ",
        "FILTER(true && NOT EXISTS { ",
        "",
        " })",
        " }",
        1,
        2,
    ),
    ("SELECT (", "(", "1", ")", " AS ?x) {}", 0, 1),
    ("SELECT (", "!(", "1", ")", " AS ?x) {}", 0, 1),
    ("SELECT (", "1 - 2 * (", "1", ")", " AS ?x) {}", 0, 1),
    (
        "SELECT (",
        "true && 1 = 1 + (false || ",
        "1",
        ")",
        " AS ?x) {}",
        0,
        1,
    ),
    ("SELECT (", "STR(", "1", ")", " AS ?x) {}", 0, 1),
    ("SELECT (", "COALESCE(?u, ", "1", ")", " AS ?x) {}", 0, 1),
    ("SELECT (", "IF(true, ", "1", ", 0)", " AS ?x) {}", 0, 1),
    ("SELECT (", "1 IN (", "1", ")", " AS ?x) {}", 0, 1),
    (
        "SELECT (",
        "<http://www.w3.org/2001/XMLSchema#string>(",
        "1",
        ")",
        " AS ?x) {}",
        0,
        1,
    ),
    (
        "ASK { <http://ex/a> ",
        "(",
        "<http://ex/p>",
        ")",
        " ?x }",
        1,
        1,
    ),
    (
        "ASK { ?x ",
        "^(<http://ex/q>?/",
        "<http://ex/p>",
        ")*",
        " ?y }",
        1,
        1,
    ),
    (
        "ASK { ?x ",
        "(!<http://ex/q>|",
        "<http://ex/p>",
        ")+",
        " ?y }",
        1,
        1,
    ),
    ("ASK { ", "[ <http://ex/p> ", "1", " ]", " }", 1, 1),
    ("ASK { ", "( ", "1", " )", " }", 1, 1),
    (
        "ASK { ",
        "<< ",
        "<http://ex/a>",
        " <http://ex/p> 1 >>",
        " }",
        1,
        1,
    ),
    (
        "ASK { <http://ex/a> <http://ex/p> 1 ",
        "{| <http://ex/p> 1 ",
        "",
        "|} ",
        "}",
        1,
        1,
    ),
    (
        "CONSTRUCT { ",
        "[ <http://ex/p> ",
        "1",
        " ]",
        " } WHERE {}",
        0,
        1,
    ),
];

#[test]
fn nesting_is_limited_to_128_levels() {
    fn nested(t: &(&str, &str, &str, &str, &str, usize, usize), n: usize) -> String {
        [t.0, &t.1.repeat(n), t.2, &t.3.repeat(n), t.4].concat()
    }
    on_a_small_stack(|| {
        let s = parse(
            "<http://ex/a> <http://ex/p> <http://ex/b> .",
            Format::Turtle,
        );
        for t in NESTED {
            let deepest = (128 - t.5) / t.6;
            let text = nested(t, deepest);
            let result = sparql::query(&s, &text, &QueryOptions::default());
            assert!(result.is_ok(), "{text}: {result:?}");
            for n in [deepest + 1, 5_000] {
                let text = nested(t, n);
                // The first delimiter beyond the limit.
                let at = text
                    .char_indices()
                    .filter(|&(i, c)| {
                        let opens = "({[".contains(c) || text[i..].starts_with("<< ");
                        i >= t.0.len() && opens
                    })
                    .nth(128 - t.5)
                    .unwrap()
                    .0;
                match sparql::query(&s, &text, &QueryOptions::default()) {
                    Err(Error::QuerySyntax { message, position }) => {
                        assert_eq!(message, "nested more than 128 levels deep", "{}", t.1);
                        assert_eq!(position, at, "{}", t.1);
                    }
                    other => panic!("{}: {other:?}", t.1),
                }
            }
        }
        // The same parser reads updates.
        let mut g = s.branch();
        let update = |n: usize| {
            format!(
                "INSERT DATA {{ <http://ex/a> <http://ex/q> {}1{} }} ; INSERT {{}} WHERE {}{}",
                "[ <http://ex/p> ".repeat(n),
                " ]".repeat(n),
                "{".repeat(n),
                "}".repeat(n)
            )
        };
        let stats = sparql::update(&mut g, &update(128), &UpdateOptions::default()).unwrap();
        assert_eq!(stats.inserted, 129);
        assert!(matches!(
            sparql::update(&mut g, &update(129), &UpdateOptions::default()),
            Err(Error::QuerySyntax { .. })
        ));
    });
}

#[test]
fn long_texts_cost_no_stack() {
    const N: usize = 100_000 / ONE_IN;
    on_a_small_stack(|| {
        let s = parse(
            "<http://ex/a> <http://ex/p> <http://ex/b> .",
            Format::Turtle,
        );
        let integer = |n: usize| format!("\"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>");
        let boolean = |b: bool| format!("\"{b}\"^^<http://www.w3.org/2001/XMLSchema#boolean>");
        let twice = (2 * N).to_string();
        for (first, next, last, value) in [
            ("1", " + 1", "", integer(N + 1)),
            ("1", " +1", "", integer(N + 1)),
            (&*twice, " - 1", "", integer(N)),
            ("1", " * 1", "", integer(1)),
            ("", "!", "false", boolean(false)),
            ("true", " && true", "", boolean(true)),
            ("false", " || false", "", boolean(false)),
            ("1 IN (1", ", 0", ")", boolean(true)),
            ("STRLEN(CONCAT('a'", ", 'a'", "))", integer(N + 1)),
        ] {
            let text = format!("SELECT ({first}{}{last} AS ?x) {{}}", next.repeat(N));
            assert_eq!(select(&s, &text), [[value]], "{next}");
        }
        for (element, solutions) in [
            ("{} ", 1),
            ("OPTIONAL {} ", 1),
            ("MINUS { <http://ex/a> ?p ?o } ", 1),
            ("VALUES ?x { 1 } ", 1),
            ("FILTER(true) ", 1),
            ("{} UNION ", N + 1),
        ] {
            let text = format!("SELECT * {{ {} {{}} }}", element.repeat(N));
            assert_eq!(select(&s, &text).len(), solutions, "{element}");
        }
        let filters = "FILTER(true) ".repeat(N);
        let text = format!("SELECT * {{ OPTIONAL {{ ?s ?p ?o {filters} }} }}");
        assert_eq!(select(&s, &text).len(), 1);
        // (All of them reify the same triple term.)
        let reifiers = "~ <http://ex/r> {| <http://ex/p> 1 |} ".repeat(N / 10);
        let text = format!("SELECT * {{ ?s ?p ?o {reifiers} }}");
        assert_eq!(select(&s, &text).len(), 0);
        let path = "<http://ex/p>|".repeat(N);
        for (path, solutions) in [
            (format!("({path}<http://ex/p>)"), N + 1),
            (format!("({path}<http://ex/p>)+"), 1),
            (format!("!({path}<http://ex/p>)"), 0),
        ] {
            let text = format!("SELECT * {{ <http://ex/a> {path} ?x }}");
            assert_eq!(select(&s, &text).len(), solutions);
        }
        let mut g = s.branch();
        let text = "INSERT DATA { <http://ex/a> <http://ex/p> 1 } ; ".repeat(1_000);
        let stats = sparql::update(&mut g, &text, &UpdateOptions::default()).unwrap();
        assert_eq!((stats.operations, stats.inserted), (1_000, 1));
    });
}

#[test]
fn a_blank_node_of_a_string_belongs_to_one_solution() {
    let s = parse("", Format::Turtle);
    let integer = |n: usize| format!("\"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>");
    let count = |q: &str| select(&s, q)[0][0].clone();
    // One per solution, wherever the expression stands.
    for q in [
        "SELECT (COUNT(DISTINCT BNODE('k')) AS ?n) { VALUES ?x { 1 2 3 } }",
        "SELECT (COUNT(DISTINCT IF(true, BNODE('k'), 0)) AS ?n) { VALUES ?x { 1 1 1 } }",
        "SELECT (COUNT(DISTINCT ?b) AS ?n) { VALUES ?x { 1 2 3 } BIND(BNODE('k') AS ?b) }",
        "SELECT (COUNT(DISTINCT ?b) AS ?n) \
         { { SELECT ?b { VALUES ?x { 1 2 3 } } GROUP BY (BNODE('k') AS ?b) } }",
        "SELECT (COUNT(*) AS ?n) \
         { VALUES ?x { 1 2 3 } BIND(BNODE('k') AS ?b) FILTER(BNODE('k') = ?b) }",
        "SELECT (COUNT(*) AS ?n) { VALUES ?x { 1 2 3 } FILTER(BNODE('k') = BNODE('k')) \
         FILTER(BNODE('k') != BNODE('j')) FILTER(BNODE() != BNODE()) }",
    ] {
        assert_eq!(count(q), integer(3), "{q}");
    }
    // The same one in every expression for a solution: BIND, FILTER, ORDER BY and SELECT.
    let rows = select(
        &s,
        "SELECT ?a (BNODE('k') AS ?b) (BNODE('j') AS ?c) { VALUES ?x { 1 2 } \
         BIND(BNODE('k') AS ?a) FILTER(isBlank(BNODE('k'))) } ORDER BY (BNODE('k') != ?a)",
    );
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r[0] == r[1] && r[0] != r[2]));
    assert!(rows[0][0] != rows[1][0] && rows[0][2] != rows[1][2]);
    // Aggregates share the blank nodes of a solution of the group, but the group is another one.
    let rows = select(
        &s,
        "SELECT (SAMPLE(BNODE('k')) AS ?a) (MIN(BNODE('k')) AS ?b) (BNODE('k') AS ?c) {}",
    );
    assert!(rows[0][0] == rows[0][1] && rows[0][0] != rows[0][2]);
    // A join makes new solutions; the pattern of EXISTS has its own, and leaves the outer alone.
    let rows = select(
        &s,
        "SELECT ?a (BNODE('k') AS ?b) \
         { VALUES ?x { 1 2 } BIND(BNODE('k') AS ?a) VALUES ?y { 1 2 } }",
    );
    let distinct = |k: usize| rows.iter().map(|r| &r[k]).collect::<BTreeSet<_>>().len();
    assert_eq!((rows.len(), distinct(0), distinct(1)), (4, 2, 4));
    assert_eq!(
        count(
            "SELECT (COUNT(*) AS ?n) { VALUES ?x { 1 2 } BIND(BNODE('k') AS ?a) \
             FILTER(EXISTS { BIND(BNODE('k') AS ?b) FILTER(?a != ?b) } && BNODE('k') = ?a) }"
        ),
        integer(2)
    );
}

#[test]
fn distinct_solutions_differ_in_a_variable_of_the_query() {
    let s = parse(
        "PREFIX : <http://example.org/> :a :p :b, :c . :b :q :d . :c :q :d . :l :list (1 2 2) .",
        Format::Turtle,
    );
    let ask = |select: &str, pattern: &str| {
        let q = format!("PREFIX : <http://example.org/> SELECT {select} {{ {pattern} }}");
        self::select(&s, &q)
    };
    let number = |t: &str| t.split('"').nth(1).unwrap().parse::<usize>().unwrap();
    let list = "?l :list/<http://www.w3.org/1999/02/22-rdf-syntax-ns#rest>* [ ?p 2 ]";
    for (pattern, all, distinct) in [
        // The middle of a sequence, a blank node and the cells of a list are not variables.
        (":a :p/:q ?d", 2, 1),
        ("[] :q ?d", 2, 1),
        ("_:x :q ?d", 2, 1),
        (list, 2, 1),
        ("?s :q ?d", 2, 2),
        // A variable counts even if only a subquery or an optional part binds it.
        ("{ SELECT ?d { ?s :q ?d } }", 2, 1),
        ("{ SELECT ?s ?d { ?s :q ?d } }", 2, 2),
        ("[] :q ?d OPTIONAL { :a :p ?x }", 4, 2),
        ("?s :q ?d FILTER EXISTS { [] :p ?s }", 2, 2),
    ] {
        assert_eq!(ask("*", pattern).len(), all, "{pattern}");
        assert_eq!(ask("DISTINCT *", pattern).len(), distinct, "{pattern}");
        let counts = ask("(COUNT(*) AS ?n) (COUNT(DISTINCT *) AS ?m)", pattern);
        let counts = (number(&counts[0][0]), number(&counts[0][1]));
        assert_eq!(counts, (all, distinct), "{pattern}");
    }
    let grouped = select(
        &s,
        "SELECT (COUNT(DISTINCT *) AS ?n) { [] ?p ?o } GROUP BY ?p HAVING (COUNT(*) > 1) ORDER BY ?p",
    );
    let grouped: Vec<usize> = grouped.iter().map(|r| number(&r[0])).collect();
    assert_eq!(grouped, [2, 1, 2, 3], "p, q, rdf:first, rdf:rest");
}

/// `pattern` with each `@` replaced by a VALUES block of the bindings in `context`; `@-x` leaves
/// out `x` (which the clause around it assigns).
fn in_context(pattern: &str, context: &[(&str, &str)]) -> String {
    let mut parts = pattern.split('@');
    let mut out = parts.next().unwrap().to_string();
    for part in parts {
        let (without, rest) = part.split_once(' ').unwrap();
        let context = context
            .iter()
            .filter(|(v, t)| *t != "-" && without != format!("-{v}"));
        let (names, terms): (Vec<_>, Vec<_>) = context.map(|(v, t)| (format!("?{v}"), *t)).unzip();
        out += &format!(
            "VALUES ({}) {{ ({}) }} {rest}",
            names.join(" "),
            terms.join(" ")
        );
    }
    out
}

#[test]
fn exists_gives_its_solution_to_subqueries() {
    let s = parse(
        "PREFIX : <http://example.org/>
         :a :p :b , :c ; :v 1 . :b :p :c ; :v 2 . :c :v 1 , 3 . :g1 { :a :p :a . :b :p :c }
         :g2 { :c :p :a }",
        Format::TriG,
    );
    let outer = "VALUES (?x ?n) { (:a 1) (:a 2) (:b 1) (:c 2) (:none 3) (UNDEF 2) (:b UNDEF) }
                 OPTIONAL { ?x :p ?y }";
    let prologue = "PREFIX : <http://example.org/>";
    let rows = select(&s, &format!("{prologue} SELECT ?x ?n ?y {{ {outer} }}"));
    assert_eq!(rows.len(), 11);
    for pattern in [
        // The projected variable is bound outside.
        "{@ { SELECT ?x {@ ?x :p ?z } } }",
        "{@ { SELECT ?x {@ VALUES ?x { :a :c } } } }",
        "{@ { SELECT ?x ?n {@ VALUES (?x ?n) { (:a UNDEF) (UNDEF 2) } } } }",
        "{@ { SELECT * {@ ?x :p ?z } VALUES ?z { :b } } }",
        "{@ { SELECT ?x {@ ?x :p ?z } OFFSET 1 } }",
        "{@ { SELECT DISTINCT ?x {@ ?z :p ?x } ORDER BY ?z LIMIT 1 } }",
        // Aggregates over the solutions that agree with it; an alias is compared.
        "{@ { SELECT ?x {@ ?x :p ?z } GROUP BY ?x HAVING (COUNT(*) > 1) } }",
        "{@ { SELECT ?x (COUNT(*) AS ?m) {@ ?x :p ?z } GROUP BY ?x } FILTER(?m = ?n) }",
        "{@ { SELECT (COUNT(*) AS ?n) {@-n ?x :p ?z } } }",
        "{@ { SELECT ?x (?w + 1 AS ?n) {@-n ?x :v ?w } } }",
        // A variable the subquery does not project, and one it only filters by.
        "{@ { SELECT ?z {@ ?y :p ?z } } }",
        "{@ { SELECT ?z {@ ?z :v ?w FILTER(?w > ?n) } } }",
        "{@ { SELECT ?z {@ ?z :v ?w FILTER(BOUND(?y)) } } }",
        // Subqueries in subqueries and in the other elements of a group.
        "{@ { SELECT ?x {@ { SELECT ?x ?w {@ ?x :v ?w } } { SELECT ?w {@ ?y :v ?w } } } } }",
        "{@ {@ { SELECT ?x {@ ?x :v ?n } } } UNION {@ ?y :v ?n } }",
        "{@ ?x :p ?z OPTIONAL {@ { SELECT ?z ?w {@ ?z :v ?w FILTER(?w > ?n) } } } FILTER(!BOUND(?w)) }",
        "{@ GRAPH ?g {@ { SELECT ?x ?z {@ ?x :p ?z } } } }",
        "{@ GRAPH ?g {@ ?z :p ?w } GRAPH ?g { { SELECT ?w {@ ?x :p ?w } } } }",
        "{@ ?z :v ?w FILTER EXISTS {@ { SELECT ?z {@ ?z :p ?y } } } FILTER(?w >= ?n) }",
        "{@ ?x :v ?w FILTER NOT EXISTS {@ { SELECT ?w {@ ?z :v ?w } GROUP BY ?w HAVING (COUNT(?z) > 1) } } }",
    ] {
        // Section 17.4.1.4 of SPARQL 1.2: the pattern, whose every group starts with the
        // solution at hand, has a solution.
        let mut expected = Vec::new();
        for row in &rows {
            let context = [("x", &*row[0]), ("n", &*row[1]), ("y", &*row[2])];
            let ask = format!("{prologue} ASK {}", in_context(pattern, &context));
            let r = sparql::query(&s, &ask, &QueryOptions::default());
            expected.push(
                r.unwrap_or_else(|e| panic!("{ask}: {e}"))
                    .boolean()
                    .unwrap(),
            );
        }
        let plain = in_context(&pattern.replace("@-n", "@"), &[]).replace("VALUES () { () }", "");
        for (word, wanted) in [("EXISTS", true), ("NOT EXISTS", false)] {
            let q = format!("{prologue} SELECT ?x ?n ?y {{ {outer} FILTER {word} {plain} }}");
            let kept = rows.iter().zip(&expected).filter(|(_, e)| **e == wanted);
            let kept: Vec<_> = kept.map(|(row, _)| row.clone()).collect();
            assert_eq!(select(&s, &q), kept, "{q}");
        }
        assert!(
            expected.contains(&true) && expected.contains(&false),
            "{pattern}"
        );
    }
    // A subquery as the whole pattern, and an assignment to a variable that is bound outside.
    let two = "\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>";
    let is = |t: &str, names: &str| names.split(' ').any(|n| t == format!("<{EX}{n}>"));
    type Keep<'a> = &'a dyn Fn(&[String]) -> bool;
    let kept: [(&str, Keep<'_>); 4] = [
        ("{ SELECT ?x { ?x :p ?z } }", &|r| is(&r[0], "a b")),
        ("{ { SELECT (:a AS ?x) {} } }", &|r| is(&r[0], "a")),
        ("{ BIND(1 + 1 AS ?n) }", &|r| r[1] == two || r[1] == "-"),
        ("{ BIND(1 / 0 AS ?n) }", &|_| true),
    ];
    for (pattern, keep) in kept {
        let q = format!("{prologue} SELECT ?x ?n ?y {{ {outer} FILTER EXISTS {pattern} }}");
        let expected: Vec<_> = rows.iter().filter(|r| keep(r)).cloned().collect();
        assert_eq!(select(&s, &q), expected, "{pattern}");
    }
}

/// `EXISTS` puts the values of a solution in place of its variables, also in triple terms. A path of
/// length zero tells: it leads from every term to itself, but from a variable only in the graph.
#[test]
fn exists_puts_its_values_into_triple_terms() {
    let patterns = [
        "<<( :a :p ?v )>> :next? ?x",
        "<<( :a :p ?v )>> :next* ?x",
        "?x :next? <<( :a :p ?v )>>",
        "?x :next* <<( :a :p ?v )>>",
        "<<( :a :p ?v )>> ^:next? ?x",
        "<<( :a :p ?v )>> :next?/:next* ?x",
        "?x :next?/:next? <<( :a :p ?v )>>",
        "<<( :a :p ?v )>> (:next?|:p) ?x",
        "<<( :a :p ?v )>> (:p|:next*) ?x",
        "<<( :a :p ?v )>> :next+ ?x",
        // Another variable of the term has no value from outside, and one that has comes twice.
        "<<( :a ?w ?v )>> :next? ?x",
        "<<( ?v :p ?v )>> :next? ?x",
        "<<( :a :p <<( :a :p ?v )>> )>> :next? ?x",
        "?x :next* <<( :a :p <<( ?v :p <<( :a :p ?v )>> )>> )>>",
        // Between two of them, and beside other patterns that the term is in.
        "<<( :a :p ?v )>> :next? <<( :a :p :b )>>",
        "<<( :a :p ?v )>> :next? <<( :a :p ?v )>>",
        "?r :says <<( :a :p ?v )>> . <<( :a :p ?v )>> :next? ?x",
        "?r :says <<( :a :p ?v )>> OPTIONAL { <<( :a :p ?v )>> :next? ?x } FILTER(BOUND(?x))",
        // In groups, subqueries and other `EXISTS`.
        "{ <<( :a :p ?v )>> :next? ?x } UNION { ?x :none :none }",
        "GRAPH :g { <<( :a :p ?v )>> :next? ?x }",
        "{ SELECT ?x { <<( :a :p ?v )>> :next? ?x } }",
        "{ SELECT ?x { { SELECT * { ?x :next? <<( :a :p ?v )>> } } } LIMIT 1 }",
        "FILTER EXISTS { <<( :a :p ?v )>> :next? ?x }",
        "FILTER NOT EXISTS { ?x :next* <<( :a :p ?v )>> }",
        "?q :p ?z FILTER EXISTS { <<( ?q :p ?v )>> :next? ?x }",
        "?x :p ?z MINUS { <<( :a :p ?v )>> :next? ?y }",
        // A value from inside is one of a variable: the last pattern is joined to it.
        "VALUES ?z { :b } <<( :a :p ?z )>> :next? ?x . :a :p ?v",
        "?y :p ?v BIND(?v AS ?z) <<( :a :p ?z )>> :next? ?x",
    ];
    // The term is nowhere, or in the graph as an object or a part of one.
    let data = [
        ":a :p :b . :g { :a :p :b }",
        ":a :p :b ; :says <<( :a :p :b )>> . :g { :a :says <<( :a :p :b )>> }",
        ":a :p :b , :c . :c :says <<( :a :p <<( :a :p :b )>> )>> ; :next <<( :a :p :c )>> .",
        ":b :next :c .",
    ];
    let values = [":b", ":c", "1", "<<( :a :p :b )>>"];
    let (mut yes, mut no, mut joined) = (0, 0, 0);
    for doc in data {
        let s = parse(&format!("PREFIX : <{EX}> {doc}"), Format::TriG);
        let ask = |text: &str| {
            let q = format!("PREFIX : <{EX}> ASK {{ {text} }}");
            let r = sparql::query(&s, &q, &QueryOptions::default());
            r.unwrap_or_else(|e| panic!("{e}: {q}")).boolean().unwrap()
        };
        for pattern in patterns {
            for value in values {
                let written = pattern.replace("?v", value);
                let expected = ask(&written);
                for (not, expected) in [("", expected), ("NOT ", !expected)] {
                    let exists = format!("FILTER {not}EXISTS {{ {pattern} }}");
                    for outside in ["VALUES ?v { @ }", "BIND(@ AS ?v)"] {
                        let q = format!("{} {exists}", outside.replace('@', value));
                        assert_eq!(ask(&q), expected, "{q}: {doc}");
                    }
                }
                if expected {
                    yes += 1
                } else {
                    no += 1
                }
                // A join is no substitution: the term must be in the graph.
                if !pattern.contains(['{', '+']) {
                    let q = format!("VALUES ?v {{ {value} }} {pattern}");
                    joined += usize::from(expected && !ask(&q));
                }
            }
        }
    }
    assert!(yes > 150 && no > 100 && joined > 30, "{yes} {no} {joined}");
}

#[test]
fn a_named_grouping_expression_is_assigned_before_grouping() {
    let s = parse("", Format::Turtle);
    let integer = |n: usize| format!("\"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>");
    let sums = "SELECT ?k (SUM(?k) AS ?s) (COUNT(?k) AS ?n) { VALUES ?x { 1 1 2 } } \
                GROUP BY (?x + 1 AS ?k)";
    assert_eq!(
        select(&s, sums),
        [
            [integer(2), integer(4), integer(2)],
            [integer(3), integer(3), integer(1)]
        ]
    );
    // Section 11.2: the same as BIND at the end of the pattern and GROUP BY the variable.
    for (select_clause, keys, bind, names, rest) in [
        (
            "?k (SUM(?k) AS ?s)",
            "(?x + 1 AS ?k)",
            "BIND(?x + 1 AS ?k)",
            "?k",
            "",
        ),
        (
            "?k ?d (COUNT(*) AS ?n)",
            "(?x + 1 AS ?k) (?k * 2 AS ?d)",
            "BIND(?x + 1 AS ?k) BIND(?k * 2 AS ?d)",
            "?k ?d",
            "",
        ),
        // The key of an unbound input is an error, which groups as an unbound variable.
        (
            "?k (COUNT(?k) AS ?n) (COUNT(*) AS ?m)",
            "(?y + 1 AS ?k)",
            "BIND(?y + 1 AS ?k)",
            "?k",
            "",
        ),
        (
            "?k (GROUP_CONCAT(?k) AS ?c)",
            "(STR(?x) AS ?k) ?y",
            "BIND(STR(?x) AS ?k)",
            "?k ?y",
            "HAVING (SUM(?x) > 1 && COUNT(?k) < 3) ORDER BY DESC(?k)",
        ),
    ] {
        let values = "VALUES (?x ?y) { (1 1) (1 UNDEF) (2 1) (3 UNDEF) (1 1) }";
        let named = format!("SELECT {select_clause} {{ {values} }} GROUP BY {keys} {rest}");
        let bound = format!("SELECT {select_clause} {{ {values} {bind} }} GROUP BY {names} {rest}");
        let rows = select(&s, &named);
        assert_eq!(rows, select(&s, &bound), "{named}");
        assert!(rows.len() > 1, "{named}");
    }
    // A key is evaluated once.
    let rows = select(
        &s,
        "SELECT ?r (SAMPLE(?r) AS ?same) { VALUES ?x { 1 2 } } GROUP BY (STRUUID() AS ?r)",
    );
    assert!(rows.len() == 2 && rows.iter().all(|r| r[0] == r[1]));
}

#[test]
fn names_are_assigned_once_and_grouping_hides_the_others() {
    // `^` marks where the error is reported.
    for text in [
        // The names of SELECT must be new to the pattern, grouped or not, to VALUES and to the
        // names of SELECT and GROUP BY before.
        "SELECT (SUM(?x) AS ^?x) { VALUES ?x { 1 2 } }",
        "SELECT (?x + 1 AS ^?x) { VALUES ?x { 1 2 } }",
        "SELECT ?x (1 AS ^?x) {}",
        "SELECT (1 AS ?x) (2 AS ^?x) {}",
        "SELECT (1 AS ^?v) {} VALUES ?v { 2 }",
        "SELECT (COUNT(*) AS ^?k) { ?s ?p ?o } GROUP BY (STR(?s) AS ?k)",
        "SELECT * { { SELECT (MIN(?o) AS ^?o) { ?s ?p ?o } } }",
        // So must those of GROUP BY.
        "SELECT ?x { VALUES ?x { 1 2 } } GROUP BY (?x + 1 AS ^?x)",
        "ASK { ?s ?p ?o } GROUP BY (STR(?s) AS ?k) (STR(?p) AS ^?k)",
        // HAVING sees the grouped variables, not those of the pattern, of SELECT or of VALUES.
        "SELECT (COUNT(*) AS ?n) { VALUES ?x { 1 2 } } HAVING ^(?x > 0)",
        "SELECT ?s { ?s ?p ?o } GROUP BY ?s HAVING (COUNT(*) > 0) ^BOUND(?o)",
        "SELECT ?s (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?s HAVING ^(?n > 1)",
        "SELECT ?s { ?s ?p ?o } GROUP BY ?s HAVING ^(?v > 1) VALUES ?v { 2 }",
        "SELECT ^?o { ?s ?p ?o } GROUP BY ?s",
        "SELECT (?s AS ?a) (?o AS ^?b) { ?s ?p ?o } GROUP BY ?s",
        "SELECT * { VALUES (?x ?y ^?x) { (1 2 3) } }",
    ] {
        let at = text.find('^').unwrap();
        match Query::parse(&text.replace('^', ""), None) {
            Err(Error::QuerySyntax { position, .. }) => assert_eq!(position, at, "{text}"),
            other => panic!("{text}: {other:?}"),
        }
    }
    assert!(Update::parse("DELETE WHERE { ?x ?p ?o }", None).is_ok());
    let twice = "INSERT { ?x ?x ?x } WHERE { { SELECT (SUM(?x) AS ?x) { VALUES ?x { 1 } } } }";
    assert!(Update::parse(twice, None).is_err());

    let s = parse("", Format::Turtle);
    let columns = |q: &str| {
        let r =
            sparql::query(&s, q, &QueryOptions::default()).unwrap_or_else(|e| panic!("{q}: {e}"));
        r.solutions().unwrap().variables().join(" ")
    };
    // A variable may be projected again, and one that nothing binds too.
    assert_eq!(
        columns("SELECT ?y ?x ?x ?none { VALUES (?x ?y) { (1 2) } }"),
        "y x none"
    );
    assert_eq!(columns("SELECT (1 AS ?x) ?x {}"), "x");
    let pattern = "{ VALUES (?k ?o) { (1 3) (2 1) (3 2) (2 9) } }";
    for (query, expected) in [
        // Aggregates may be compared, and a name that only an aggregate mentions is new.
        ("SELECT (COUNT(?o) AS ?n) { P } HAVING (SUM(?k) > 0)", "4"),
        ("SELECT (COUNT(?q) AS ?q) { P }", "0"),
        (
            "SELECT ?k { P } GROUP BY ?k HAVING (?k > 1 && COUNT(*) < 2)",
            "3",
        ),
        // Without grouping, HAVING is a FILTER.
        ("SELECT ?o { P } HAVING (?o > 2)", "3 9"),
        // The pattern of EXISTS has variables of its own.
        (
            "SELECT ?k { P } GROUP BY ?k HAVING EXISTS { VALUES ?o { 7 } FILTER(?o = 7) }",
            "1 2 3",
        ),
        // ORDER BY samples what grouping hides, and sees the names of SELECT.
        ("SELECT ?k { P } GROUP BY ?k ORDER BY ?o", "2 3 1"),
        (
            "SELECT ?k { P } GROUP BY ?k ORDER BY DESC(?o + SUM(?o)) ?k",
            "2 1 3",
        ),
        (
            "SELECT ?k (COUNT(*) AS ?n) { P } GROUP BY ?k ORDER BY DESC(?n) DESC(?k)",
            "2 3 1",
        ),
    ] {
        let rows = select(&s, &query.replace("{ P }", pattern));
        let first: Vec<&str> = rows
            .iter()
            .map(|r| r[0].split('"').nth(1).unwrap())
            .collect();
        assert_eq!(first.join(" "), expected, "{query}");
    }
}

#[test]
fn operators_bind_as_in_the_grammar() {
    // tests/python/test_sparql.py compares generated expressions with Python.
    let s = parse("", Format::Turtle);
    let value = |e: &str| {
        let rows = select(&s, &format!("SELECT ({e} AS ?x) {{}}"));
        rows[0][0].split('"').nth(1).unwrap().to_string()
    };
    for (expression, expected) in [
        ("1 - 2 - 3", "-4"),
        ("1 - (2 - 3)", "2"),
        ("2 + 3 * 4 - 1", "13"),
        ("8 / 2 / 2", "2.0"),
        ("8 / (4 / 2)", "4.0"),
        ("(1 + 2) * 3 * 2", "18"),
        ("1 -2 -3", "-4"),
        ("1 +2 *3", "7"),
        ("-(2) * -3", "6"),
        ("1 + 2 = 3 && 4 > 3 || false && false", "true"),
        ("(true || true) && false", "false"),
        ("!false && 2 IN (1, 1 + 1) && 3 NOT IN (1)", "true"),
    ] {
        assert_eq!(value(expression), expected, "{expression}");
    }
    for bad in [
        "1 = 1 = 1",
        "1 IN (1) = true",
        "1 IN (1) + 1",
        "1 = 1 IN (1)",
    ] {
        let e = Query::parse(&format!("SELECT ({bad} AS ?x) {{}}"), None);
        assert!(matches!(e, Err(Error::QuerySyntax { .. })), "{bad}");
    }
}

/// The value of an expression, as an N-Triples term without the namespace of XSD.
fn value(s: &Snapshot, expression: &str) -> String {
    let xsd = "http://www.w3.org/2001/XMLSchema#";
    let q = format!("PREFIX xsd: <{xsd}> SELECT (({expression}) AS ?x) {{}}");
    select(s, &q)[0][0].replace(&format!("^^<{xsd}"), "^^<")
}

#[test]
fn a_string_casts_to_the_number_it_denotes() {
    let s = parse("", Format::Turtle);
    // On either side of the middle between two floats (1 and 1 + 2^-23, and around it for
    // others), where a double in between would decide the other way; subnormals and limits.
    for text in [
        "1.00000005960464478",
        "-1.00000005960464478",
        "1.00000005960464477",
        "1.000000059604644775390625",
        "7.038531e-26",
        "7.006492321624086e-46",
        "3.4028235677973366e38",
        "1e-60",
        "INF",
        "16777217",
    ] {
        for number in ["float", "double"] {
            let cast = value(&s, &format!("xsd:{number}('{text}')"));
            let same = value(
                &s,
                &format!("xsd:{number}('{text}') = '{text}'^^xsd:{number}"),
            );
            assert_eq!(same, "\"true\"^^<boolean>", "{text} is {cast}");
            assert!(cast.ends_with(&format!("^^<{number}>")), "{cast}");
        }
    }
    assert_eq!(
        value(&s, "xsd:float(' 1.00000005960464478 ')"),
        "\"1.0000001E0\"^^<float>"
    );
    // Numbers cast by value: a double, an exact decimal and an integer.
    assert_eq!(
        value(&s, "xsd:float(1.00000005960464478e0)"),
        "\"1.0E0\"^^<float>"
    );
    assert_eq!(
        value(&s, "xsd:float(1.00000005960464478)"),
        "\"1.0000001E0\"^^<float>"
    );
    assert_eq!(value(&s, "xsd:float(16777217)"), "\"1.6777216E7\"^^<float>");
}

#[test]
fn a_time_casts_to_the_string_of_its_value() {
    let s = parse("", Format::Turtle);
    let columns = |time: &str, datatype: &str| {
        let literal = format!("'{time}'^^xsd:{datatype}");
        ["STR", "xsd:string", "DAY"].map(|f| value(&s, &format!("{f}({literal})")))
    };
    for (time, datatype, string, day) in [
        (
            "2022-01-01T24:00:00+00:00",
            "dateTime",
            "2022-01-02T00:00:00Z",
            "2",
        ),
        (
            "2022-12-31T24:00:00-05:00",
            "dateTimeStamp",
            "2023-01-01T00:00:00-05:00",
            "1",
        ),
        (
            "2022-05-03T10:07:59.000+00:00",
            "dateTime",
            "2022-05-03T10:07:59Z",
            "3",
        ),
        (
            "2022-05-03T10:07:59.120",
            "dateTime",
            "2022-05-03T10:07:59.12",
            "3",
        ),
    ] {
        let expected = [
            format!("\"{time}\""),
            format!("\"{string}\""),
            format!("\"{day}\"^^<integer>"),
        ];
        assert_eq!(columns(time, datatype), expected);
    }
    assert_eq!(
        value(&s, "xsd:string('2022-05-03-00:00'^^xsd:date)"),
        "\"2022-05-03Z\""
    );
    // What has no value casts to nothing, as for numbers. Other datatypes keep their text.
    assert_eq!(value(&s, "xsd:string('2022-02-30'^^xsd:date)"), "-");
    assert_eq!(value(&s, "xsd:string('x'^^xsd:dateTime)"), "-");
    assert_eq!(
        value(&s, "xsd:string('24:00:00'^^xsd:time)"),
        "\"24:00:00\""
    );
}

#[test]
fn group_concat_takes_the_strings_that_concat_takes() {
    let s = parse("", Format::Turtle);
    let q = |values: &str| {
        format!(
            "SELECT (GROUP_CONCAT(?x) AS ?a) (CONCAT('', SAMPLE(?x)) AS ?b)
                    (GROUP_CONCAT(STR(?x)) AS ?c) {{ VALUES ?x {{ {values} }} }}"
        )
    };
    for (one, text) in [
        ("1", None),
        ("<urn:x>", None),
        ("true", None),
        (
            "'2022-01-01'^^<http://www.w3.org/2001/XMLSchema#date>",
            None,
        ),
        ("'a'", Some("\"a\"")),
        ("'a'@en", Some("\"a\"")),
    ] {
        let row = &select(&s, &q(one))[0];
        assert_eq!(row[0], text.unwrap_or("-"), "{one}");
        assert_eq!(row[0] == "-", row[1] == "-", "{one}");
        assert_ne!(row[2], "-", "{one}");
    }
    // One that is no string is enough.
    assert_eq!(
        select(&s, &q("'a' 1 <urn:x>")),
        [["-", "\"a\"", "\"a 1 urn:x\""]]
    );
    assert_eq!(select(&s, &q("'a' 'b'@en"))[0][0], "\"a b\"");
}

#[test]
fn substr_adds_integers_exactly() {
    let s = parse("", Format::Turtle);
    let long = "9007199254740992"; // 2^53, above which a double rounds
    for (arguments, expected) in [
        // As doubles the lengths are ...996 and ...996: one too long and one too short.
        (format!("'12345', -{long}, 9007199254740995"), "12"),
        (format!("'12345', -{long}, 9007199254740997"), "1234"),
        (format!("'日本🎉語です', -{long}, 9007199254740995"), "日本"),
        (
            format!("'日本🎉語です', -{long}, 9007199254740997"),
            "日本🎉語",
        ),
        (format!("'12345', -{long}.0, 9007199254740995.0"), "12"),
        ("'12345', -1e0, 3e0".into(), "1"),
        // Beyond every machine integer.
        (
            format!("'12345', -{long}{long}{long}, {long}{long}{long}"),
            "",
        ),
        (format!("'12345', 2, {long}{long}{long}"), "2345"),
        (format!("'12345', -{long}{long}{long}"), "12345"),
        (format!("'12345', {long}{long}{long}"), ""),
        ("'12345', 3, -1".into(), ""),
        // The examples of XPath with rounding, infinities and NaN.
        ("'12345', 1.5, 2.6".into(), "234"),
        ("'12345', 0, 3".into(), "12"),
        ("'12345', 5, -3".into(), ""),
        ("'12345', -3, 5".into(), "1"),
        ("'12345', xsd:double('NaN'), 3".into(), ""),
        ("'12345', 1, xsd:double('NaN')".into(), ""),
        ("'12345', xsd:double('NaN')".into(), ""),
        ("'12345', -42, xsd:double('INF')".into(), "12345"),
        ("'12345', xsd:double('-INF'), xsd:double('INF')".into(), ""),
        ("'12345', xsd:float('-INF')".into(), "12345"),
    ] {
        let found = value(&s, &format!("SUBSTR({arguments})"));
        assert_eq!(found, format!("\"{expected}\""), "{arguments}");
    }
}

#[test]
fn an_unbound_value_is_a_value_to_an_aggregate() {
    let s = parse("", Format::Turtle);
    let columns = "(MIN(?x) AS ?a) (MAX(?x) AS ?b) (GROUP_CONCAT(STR(?x)) AS ?c) (SUM(?x) AS ?d)
                   (SAMPLE(?x) AS ?e) (COUNT(?x) AS ?f)";
    for (values, expected) in [
        ("1 2", ["1", "2", "1 2", "3", "1", "2"]),
        ("UNDEF 2 1", ["-", "2", "-", "-", "2", "2"]),
        ("UNDEF", ["-", "-", "-", "-", "-", "0"]),
        ("", ["-", "-", "", "0", "-", "0"]),
    ] {
        let q = format!("SELECT {columns} {{ VALUES ?x {{ {values} }} }}");
        let rows = select(&s, &q);
        let text = |v: &String| v.split('"').nth(1).unwrap_or(v).to_string();
        assert_eq!(
            rows[0].iter().map(text).collect::<Vec<_>>(),
            expected,
            "{q}"
        );
    }
}

#[test]
fn the_average_of_no_values_is_zero() {
    let s = parse(
        "PREFIX : <http://example.org/> :a a :Sensor ; :v 1, 2.0 . :b a :Sensor .",
        Format::Turtle,
    );
    let xsd = "http://www.w3.org/2001/XMLSchema#";
    for (values, average) in [
        ("", "integer 0"),
        ("UNDEF UNDEF", "integer 0"),
        ("1 2", "decimal 1.5"),
        // The sum of a value and an error is an error, and so is a value that is not a number.
        ("1 UNDEF", "-"),
        ("'x'", "-"),
        ("'x' UNDEF", "-"),
        ("<http://example.org/a>", "-"),
    ] {
        for aggregate in ["AVG(?x)", "AVG(DISTINCT ?x)", "AVG(?x + 0)"] {
            // Adding 0 to a value that is not a number is an error, like an unbound variable.
            let average = match aggregate {
                "AVG(?x + 0)" if !values.contains(['1', '2']) => "integer 0",
                _ => average,
            };
            let q = format!("SELECT ({aggregate} AS ?a) {{ VALUES ?x {{ {values} }} }}");
            let expected = average
                .split_once(' ')
                .map(|(t, v)| format!("\"{v}\"^^<{xsd}{t}>"));
            assert_eq!(select(&s, &q), [[expected.unwrap_or("-".into())]], "{q}");
        }
    }
    let grouped = "PREFIX : <http://example.org/> SELECT ?s (AVG(?v) AS ?a) (SUM(?v) AS ?t)
                   { ?s a :Sensor OPTIONAL { ?s :v ?v } } GROUP BY ?s HAVING (AVG(?v) >= 0) ORDER BY ?s";
    let rows = select(&s, grouped);
    assert_eq!(
        rows[0][1..],
        [
            format!("\"1.5\"^^<{xsd}decimal>"),
            format!("\"3.0\"^^<{xsd}decimal>")
        ]
    );
    assert_eq!(rows[1][1..], [format!("\"0\"^^<{xsd}integer>"), "-".into()]);
}

#[test]
fn round_gives_the_nearest_whole_number() {
    let s = parse("", Format::Turtle);
    for (x, rounded) in [
        ("4503599627370497E0", "\"4.503599627370497E15\"^^<double>"),
        ("-4503599627370497E0", "\"-4.503599627370497E15\"^^<double>"),
        ("0.49999999999999994E0", "\"0.0E0\"^^<double>"),
        ("-0.0E0", "\"-0.0E0\"^^<double>"),
        ("-0.5E0", "\"-0.0E0\"^^<double>"),
        ("-2.5E0", "\"-2.0E0\"^^<double>"),
        ("'8388609'^^xsd:float", "\"8.388609E6\"^^<float>"),
        ("-2.5", "\"-2.0\"^^<decimal>"),
        ("0.49999999999999999999999999999", "\"0.0\"^^<decimal>"),
        ("7", "\"7\"^^<integer>"),
    ] {
        assert_eq!(value(&s, &format!("ROUND({x})")), rounded, "{x}");
    }
}

#[test]
fn nan_is_not_equal_to_itself() {
    let s = parse(
        "PREFIX : <http://example.org/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
         :f :v 'NaN'^^xsd:float . :d :v 'NaN'^^xsd:double . :e :v 1e0 . :o :v 'NaN'^^:other .",
        Format::Turtle,
    );
    let tests =
        "(?x = ?x AS ?eq) (?x != ?x AS ?ne) (?x IN (1, ?x) AS ?in) (?x NOT IN (?x, 1) AS ?out)
                 (?x <= ?x AS ?le) (sameTerm(?x, ?x) AS ?same)";
    for nans in [
        "VALUES ?x { 'NaN'^^xsd:float 'NaN'^^xsd:double }",
        "VALUES ?s { :f :d } ?s :v ?x",
        "VALUES ?zero { 0e0 'INF'^^xsd:float } BIND(?zero - ?zero + 0e0 / 0e0 AS ?x)",
    ] {
        let q = format!(
            "PREFIX : <http://example.org/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
             SELECT {tests} {{ {nans} }}"
        );
        let truth: Vec<Vec<bool>> = select(&s, &q)
            .iter()
            .map(|r| r.iter().map(|t| t.starts_with("\"true\"")).collect())
            .collect();
        assert_eq!(
            truth,
            [[false, true, false, true, false, true]; 2],
            "{nans}"
        );
    }
    let names = |filter: &str| {
        let q = format!(
            "PREFIX : <http://example.org/> SELECT ?s {{ ?s :v ?x FILTER({filter}) }} ORDER BY ?s"
        );
        let rows = select(&s, &q);
        rows.iter()
            .map(|r| r[0][EX.len() + 1..].trim_end_matches('>').to_string())
            .collect::<String>()
    };
    // Joins compare terms, and a term of an unknown datatype is equal to itself.
    assert_eq!(
        (names("?x != ?x"), names("?x = ?x")),
        ("df".into(), "eo".into())
    );
    assert_eq!(select(&s, "SELECT * { ?s ?p ?x . ?t ?p ?x }").len(), 4);
}

/// Terms as a query writes them. Many of a line are equal to each other in some types only, or cannot be
/// compared, or differ by little.
const ALIKE: [&[&str]; 10] = [
    &[
        "<urn:a>",
        "<urn:b>",
        "'urn:a'",
        "'a'",
        "'b'",
        "''",
        "'a'@en",
        "'a'@fr",
        "'b'@en",
        "'a'@en--ltr",
        "'a'@en--rtl",
    ],
    &[
        "true",
        "false",
        "'1'^^xsd:boolean",
        "'0'^^xsd:boolean",
        "'yes'^^xsd:boolean",
        "'true'",
        "1",
    ],
    &[
        "1",
        "1.0",
        "1e0",
        "'1'^^xsd:float",
        "'01'^^xsd:integer",
        "'1'^^xsd:byte",
        "'+1.00'^^xsd:decimal",
        "'1'",
        "2",
        "2.5",
        "'300'^^xsd:byte",
    ],
    // Both zeros, no number, and numbers that are infinite in a narrower type.
    &[
        "0",
        "0.0",
        "0e0",
        "-0e0",
        "'-0'^^xsd:float",
        "'NaN'^^xsd:float",
        "'NaN'^^xsd:double",
        "'INF'^^xsd:float",
        "'INF'^^xsd:double",
        "'-INF'^^xsd:double",
        "1000000000000000000000000000000000000000",
        "1e39",
    ],
    // Equal as floats or as doubles, but not in the wider types or as they are.
    &[
        "16777216",
        "16777217",
        "'16777216'^^xsd:float",
        "16777216e0",
        "16777217e0",
        "9007199254740992",
        "9007199254740993",
        "9007199254740992e0",
        "'9007199254740992'^^xsd:float",
    ],
    // On both sides of the middle between two floats, where rounding twice goes wrong.
    &[
        "0.1",
        "0.1e0",
        "'0.1'^^xsd:float",
        "0.100000001490116119384765625",
        "1.00000005960464478",
        "1.00000005960464478e0",
        "'1.0000001'^^xsd:float",
        "'1'^^xsd:float",
    ],
    // One instant in three ways, and 14 hours from the local time in both directions, a little less and more.
    &[
        "'2024-01-01T12:00:00'^^xsd:dateTime",
        "'2024-01-01T12:00:00.0'^^xsd:dateTime",
        "'2024-01-01T12:00:00Z'^^xsd:dateTime",
        "'2024-01-01T21:00:00+09:00'^^xsd:dateTime",
        "'2024-01-01T12:00:00Z'^^xsd:dateTimeStamp",
        "'2024-01-02T01:59:59.9Z'^^xsd:dateTime",
        "'2024-01-02T02:00:00Z'^^xsd:dateTime",
        "'2024-01-02T02:00:00.01Z'^^xsd:dateTime",
        "'2023-12-31T22:00:00Z'^^xsd:dateTime",
        "'2023-12-31T21:59:59.99Z'^^xsd:dateTime",
        "'2024-01-05T00:00:00'^^xsd:dateTime",
        "'2024-01-04T24:00:00'^^xsd:dateTime",
        "'2024-13-01T00:00:00'^^xsd:dateTime",
    ],
    &[
        "'2024-01-01'^^xsd:date",
        "'2024-01-01Z'^^xsd:date",
        "'2024-01-01+14:00'^^xsd:date",
        "'2023-12-31-10:00'^^xsd:date",
        "'2024-01-02'^^xsd:date",
        "'2024-03-01'^^xsd:date",
        "'2024-03-01Z'^^xsd:date",
        "'2024-02-30'^^xsd:date",
        "'2024-01-01T00:00:00'^^xsd:dateTime",
    ],
    // Without a known value.
    &[
        "'a'^^<urn:dt>",
        "'b'^^<urn:dt>",
        "'a'^^<urn:other>",
        "'P1D'^^xsd:duration",
        "'a'^^xsd:integer",
        "'a'",
        "<urn:a>",
        "1",
    ],
    &[
        "<<( <urn:a> <urn:p> 1 )>>",
        "<<( <urn:a> <urn:p> 1e0 )>>",
        "<<( <urn:a> <urn:q> 1 )>>",
        "<<( <urn:a> <urn:p> 'NaN'^^xsd:double )>>",
        "<<( <urn:a> <urn:p> 'a'^^<urn:dt> )>>",
        "<<( <urn:a> <urn:p> 'b'^^<urn:dt> )>>",
        "<<( <urn:b> <urn:p> 'b'^^<urn:dt> )>>",
        "<<( <urn:a> <urn:p> '2024-01-01'^^xsd:date )>>",
        "<<( <urn:a> <urn:p> '2024-01-01Z'^^xsd:date )>>",
        "<<( <urn:a> <urn:p> <urn:a> )>>",
        "<<( <urn:a> <urn:p> <<( <urn:a> <urn:p> 1 )>> )>>",
        "<<( <urn:a> <urn:p> <<( <urn:a> <urn:p> 1.0 )>> )>>",
        "<<( <urn:a> <urn:p> <<( <urn:a> <urn:p> 'a'^^<urn:dt> )>> )>>",
        "'a'^^<urn:dt>",
    ],
];

/// `IN` against its definition, a walk over the list: true at the first item that is equal, else an error if
/// one comparison was one, else false.
#[test]
fn in_is_equality_with_one_item_after_the_other() {
    const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
    const COMPUTED: [&str; 15] = [
        "?x + 0",
        "?x * 1e0",
        "-?x",
        "xsd:float(?x)",
        "xsd:boolean(?x)",
        "xsd:dateTime(STR(?x))",
        "STR(?x)",
        "STRDT(STR(?x), <urn:dt>)",
        "STRLANG(STR(?x), 'EN')",
        "IRI(STR(?x))",
        "DATATYPE(?x)",
        "TRIPLE(<urn:a>, <urn:p>, ?x)",
        "OBJECT(?x)",
        "BNODE()",
        "?unbound",
    ];
    const OTHERS: [&str; 9] = [
        "?y",
        "?y",
        "?unbound",
        "?y + 0",
        "1 / 0",
        "STR(?y)",
        "COALESCE(?unbound, ?y)",
        "TRIPLE(<urn:a>, <urn:p>, ?y)",
        "?x",
    ];
    // Some of the terms are nodes of the data, and so is a blank node.
    let pool = ALIKE.concat();
    let nodes: Vec<&str> = pool.iter().step_by(5).copied().collect();
    let doc = format!(
        "PREFIX xsd: <{XSD}> <urn:s> <urn:x> {}, _:b ; <urn:y> _:b .",
        nodes.join(", ")
    );
    let s = parse(&doc, Format::Turtle);
    let mut rng = Rng(693);
    // True, false and errors.
    let mut outcomes = [0; 3];
    for _ in 0..400 {
        let alike = [(); 2].map(|()| ALIKE[rng.below(ALIKE.len())]);
        let mut cell = || match rng.below(12) {
            0 => "UNDEF",
            1 | 2 => rng.pick(&pool),
            k => rng.pick(alike[k % 2]),
        };
        let table: String = (0..50)
            .map(|_| format!("({} {}) ", cell(), cell()))
            .collect();
        let pattern = format!(
            "{{ VALUES (?x ?y) {{ {table} }} }} UNION {{ <urn:s> <urn:x> ?x ; <urn:y> ?y }}"
        );
        let left = match rng.below(2) {
            0 => "?x",
            _ => rng.pick(&COMPUTED),
        };
        let items: Vec<&str> = (0..[0, 1, 2, 3, 5, 8, 13, 40][rng.below(8)])
            .map(|_| match rng.below(12) {
                0 => rng.pick(&OTHERS),
                1 => rng.pick(&pool),
                k => rng.pick(alike[k % 2]),
            })
            .collect();
        let list = items.join(", ");
        let run = |select: &str, more: &str| -> Vec<Vec<Option<String>>> {
            let q = format!("PREFIX xsd: <{XSD}> SELECT {select} {{ {pattern} {more} }}");
            let r = sparql::query(&s, &q, &QueryOptions::default());
            rows_of(r.unwrap_or_else(|e| panic!("{e}: {q}")))
        };
        let truth = |t: &Option<String>| t.as_ref().map(|t| t.starts_with("\"true\""));

        let equal = |(i, item): (usize, &&str)| format!("BIND(({left}) = ({item}) AS ?e{i}) ");
        let equal: String = items.iter().enumerate().map(equal).collect();
        let names: String = (0..items.len()).map(|i| format!("?e{i} ")).collect();
        let rows = run(
            &format!("?x ?y ?left {names}"),
            &format!("BIND({left} AS ?left) {equal}"),
        );
        let walk = |row: &Vec<Option<String>>| -> Option<bool> {
            row[2].as_ref()?;
            let mut error = false;
            for equal in row[3..].iter().map(truth) {
                match equal {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => error = true,
                }
            }
            (!error).then_some(false)
        };
        let expected: Vec<Option<bool>> = rows.iter().map(walk).collect();

        let both: Vec<[Option<bool>; 2]> = expected.iter().map(|b| [*b, b.map(|b| !b)]).collect();
        let (is_in, is_not) = (
            format!("{left} IN ({list})"),
            format!("{left} NOT IN ({list})"),
        );
        for (select, bind) in [
            (
                "?in ?out".to_string(),
                format!("BIND({is_in} AS ?in) BIND({is_not} AS ?out)"),
            ),
            (
                format!("({is_in} AS ?in) ({is_not} AS ?out)"),
                String::new(),
            ),
        ] {
            let got = run(&select, &bind);
            let got: Vec<[Option<bool>; 2]> =
                got.iter().map(|r| [truth(&r[0]), truth(&r[1])]).collect();
            for ((got, expected), row) in got.iter().zip(&both).zip(&rows) {
                assert_eq!(got, expected, "{is_in} {bind}: {row:?}");
            }
            assert_eq!(got.len(), rows.len());
        }
        for (filter, passes) in [(&is_in, true), (&is_not, false)] {
            let kept = rows
                .iter()
                .zip(&expected)
                .filter(|(_, b)| **b == Some(passes));
            let kept: Vec<&[Option<String>]> = kept.map(|(row, _)| &row[..2]).collect();
            assert_eq!(run("?x ?y", &format!("FILTER({filter})")), kept, "{filter}");
        }
        for b in expected {
            outcomes[b.map_or(2, |b| usize::from(!b))] += 1;
        }
    }
    assert!(outcomes.iter().all(|&n| n > 3_000), "{outcomes:?}");
}

#[test]
fn a_list_is_evaluated_up_to_the_first_equal_item() {
    let s = parse("", Format::Turtle);
    // `NOW()` without a time ends the query, and a call of `RAND()` changes the value of the next one.
    let mut errors = 0;
    for list in [
        &["1", "NOW()"][..],
        &["NOW()", "1"],
        &["2", "NOW()", "1"],
        &["2", "3", "NOW()"],
        &["1", "RAND()"],
        &["RAND()", "1"],
        &["1 / 0", "2", "RAND()", "3", "RAND()", "1", "RAND()"],
        &["2", "RAND()", "1 / 0"],
    ] {
        let run = |e: String| {
            let q = format!("SELECT ({e} AS ?a) (RAND() AS ?b) {{}}");
            sparql::query(&s, &q, &QueryOptions::default()).map(rows_of)
        };
        let equal: Vec<String> = list.iter().map(|item| format!("1 = {item}")).collect();
        let found = run(format!("1 IN ({})", list.join(", ")));
        assert_eq!(found, run(equal.join(" || ")), "{list:?}");
        errors += usize::from(found.is_err());
    }
    assert_eq!(errors, 3);
}

#[test]
fn the_name_of_a_block_has_letters_digits_and_hyphens() {
    let s = parse("", Format::Turtle);
    for (name, flags, valid) in [
        ("IsBasicLatin", "", true),
        ("IsLatin-1Supplement", "", true),
        ("IsBasic_Latin", "", false),
        ("IsBasic Latin", "", false),
        ("IsBasic_Latin", "x", false),
        // The flag removes the space before the pattern is read.
        ("IsBasic Latin", "x", true),
    ] {
        let arguments = |rest: &str| format!("('A\u{e9}', '\\\\p{{{name}}}'{rest}, '{flags}')");
        let matches = value(&s, &format!("REGEX{}", arguments("")));
        let replaced = value(&s, &format!("REPLACE{}", arguments(", '-'")));
        if !valid {
            assert_eq!([matches, replaced], ["-", "-"], "{name} {flags}");
            continue;
        }
        assert_eq!(matches, "\"true\"^^<boolean>", "{name} {flags}");
        let expected = if name.contains('1') { "A-" } else { "-\u{e9}" };
        assert_eq!(replaced, format!("\"{expected}\""), "{name} {flags}");
    }
}

#[test]
fn regex_and_replace_are_xpath_functions() {
    let s = parse(
        r#"PREFIX : <http://example.org/>
        :a :name "Tokyo-2024"@en . :b :name "tokyo-24" . :c :name "Line one\nline two" .
        :d :code "AB12" ."#,
        Format::Turtle,
    );
    let names = |filter: &str| -> Vec<String> {
        select(
            &s,
            &format!("SELECT ?s {{ ?s <{EX}name> ?n FILTER({filter}) }} ORDER BY ?s"),
        )
        .into_iter()
        .map(|row| {
            row[0]
                .trim_start_matches('<')
                .trim_start_matches(EX)
                .trim_end_matches('>')
                .to_string()
        })
        .collect()
    };
    // XML Schema syntax with the XPath anchors; the text may be a language-tagged string.
    assert_eq!(names(r#"REGEX(?n, "^\\p{Lu}[a-z]+-\\d{4}$")"#), ["a"]);
    assert_eq!(names(r#"REGEX(?n, "^tokyo", "i")"#), ["a", "b"]);
    // m: anchors at line ends; s: . matches a newline; x: white space is removed.
    assert_eq!(names(r#"REGEX(?n, "one$", "m")"#), ["c"]);
    assert_eq!(names(r#"REGEX(?n, "one.line")"#), Vec::<String>::new());
    assert_eq!(names(r#"REGEX(?n, "one.line", "s")"#), ["c"]);
    assert_eq!(names(r#"REGEX(?n, "t o k y o - 2 4", "x")"#), ["b"]);
    // q: the pattern is a plain string.
    assert_eq!(names(r#"REGEX(?n, "y.-")"#), ["a", "b"]);
    assert_eq!(names(r#"REGEX(?n, "y.-", "q")"#), Vec::<String>::new());
    // An invalid pattern or flag, a back-reference and a non-string are expression errors.
    assert_eq!(names(r#"REGEX(?n, "(")"#), Vec::<String>::new());
    assert_eq!(names(r#"REGEX(?n, "a", "g")"#), Vec::<String>::new());
    assert_eq!(names(r#"REGEX(?n, "(o)\\1")"#), Vec::<String>::new());
    assert_eq!(names(r#"!REGEX(?s, "a")"#), Vec::<String>::new());
    // So is one that nests too deep, in groups or in class subtractions.
    let deep = |open: &str, inner: &str, close: &str, n: usize| {
        let pattern = format!("{}{inner}{}", open.repeat(n), close.repeat(n));
        names(&format!("REGEX(?n, \"{pattern}\")"))
    };
    assert_eq!(deep("(", "o", ")", 128), ["a", "b", "c"]);
    assert_eq!(deep("(", "o", ")", 10_000), Vec::<String>::new());
    assert_eq!(deep("[o-", "[b]", "]", 20_000), Vec::<String>::new());
    assert_eq!(
        names(r#"!BOUND(?nothing) || REGEX(?n, "(")"#),
        ["a", "b", "c"]
    );

    let replaced = |expr: &str| -> Vec<String> {
        select(
            &s,
            &format!("SELECT ?r {{ <{EX}a> <{EX}name> ?n BIND({expr} AS ?r) }}"),
        )
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
    };
    // $n groups; the result keeps the language tag of the text.
    assert_eq!(
        replaced(r#"REPLACE(?n, "(\\w+)-(\\d+)", "$2/$1")"#),
        ["\"2024/Tokyo\"@en"]
    );
    assert_eq!(
        replaced(r#"REPLACE(?n, "O", "0", "i")"#),
        ["\"T0ky0-2024\"@en"]
    );
    assert_eq!(
        replaced(r#"REPLACE(?n, "-", "\\$")"#),
        ["\"Tokyo$2024\"@en"]
    );
    // Thousands of groups cost nothing if the replacement does not use them.
    let many = format!("{}y", "(k)?".repeat(12_000));
    assert_eq!(
        replaced(&format!("REPLACE(?n, \"{many}\", \"<$1$2>\")")),
        ["\"To<k>o-2024\"@en"]
    );
    // A pattern that matches the empty string and an invalid replacement are errors.
    assert_eq!(replaced(r#"REPLACE(?n, "x*", "-")"#), ["-"]);
    assert_eq!(replaced(r#"REPLACE(?n, "o", "$")"#), ["-"]);
    assert_eq!(
        replaced(r#"REPLACE(<http://example.org/a>, "a", "b")"#),
        ["-"]
    );
}

#[test]
fn json_results_escape_control_characters_and_line_separators() {
    let s = parse("<http://e/s> <http://e/p> 1 .", Format::Turtle);
    let text = "\\u0001\\b\\f\\n\\r\\t\\\"\\\\/\\u007F\\u2028\\u2029\u{e9}\u{1f600}";
    let q = format!("SELECT ?x {{ BIND(\"{text}\" AS ?x) }}");
    let json = sparql::query(&s, &q, &QueryOptions::default()).unwrap();
    let expected = "\\u0001\\u0008\\u000c\\n\\r\\t\\\"\\\\/\u{7f}\\u2028\\u2029\u{e9}\u{1f600}";
    assert_eq!(
        json.to_json().unwrap(),
        format!(
            "{{\"head\":{{\"vars\":[\"x\"]}},\"results\":{{\"bindings\":[\
             {{\"x\":{{\"type\":\"literal\",\"value\":\"{expected}\"}}}}]}}}}"
        )
    );
}

#[test]
fn dates_without_a_time_zone_are_sorted_as_if_in_utc() {
    let s = parse("", Format::Turtle);
    // In this order, although `<` leaves the ones without a time zone open.
    let sorted = [
        "'-0001-12-31T23:59:59Z'^^xsd:dateTime",
        "'1969-12-31T23:59:59.9Z'^^xsd:dateTime",
        "'2024-03-01T00:30:00+01:00'^^xsd:dateTime",
        "'2024-02-29T23:30:00.05'^^xsd:dateTime",
        "'2024-02-29T23:30:00.5Z'^^xsd:dateTime",
        "'2024-02-29T23:30:01'^^xsd:dateTime",
        "'2024-02-29T23:00:00-01:00'^^xsd:dateTime",
        "'2024-03-01T00:00:00.000000000000000000000001'^^xsd:dateTime",
    ];
    let days = [
        "'1969-12-31'^^xsd:date",
        "'2024-02-29+01:00'^^xsd:date",
        "'2024-02-29'^^xsd:date",
        "'2024-02-29-01:00'^^xsd:date",
        "'2024-03-01Z'^^xsd:date",
    ];
    for expected in [&sorted[..], &days[..]] {
        let rows: Vec<String> = (0..expected.len())
            .map(|i| i * 3 % expected.len())
            .map(|i| format!("({} {i})", expected[i]))
            .collect();
        let q = format!(
            "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
             SELECT ?i {{ VALUES (?x ?i) {{ {} }} }} ORDER BY ?x",
            rows.join(" ")
        );
        let r = sparql::query(&s, &q, &QueryOptions::default()).unwrap();
        let order: Vec<String> = r
            .to_json()
            .unwrap()
            .split("\"value\":\"")
            .skip(1)
            .map(|v| v.split('"').next().unwrap().to_owned())
            .collect();
        let numbers: Vec<String> = (0..expected.len()).map(|i| i.to_string()).collect();
        assert_eq!(order, numbers);
    }
    let open = "'2024-02-29T23:30:01'^^xsd:dateTime < '2024-02-29T23:00:00-01:00'^^xsd:dateTime";
    assert_eq!(value(&s, open), "-");
}

#[test]
fn delete_and_insert_clauses_are_read_the_same_with_and_without_with() {
    let error = |text: &str| match Update::parse(text, None) {
        Err(Error::QuerySyntax { position, message }) => (position, message),
        other => panic!("{text}: {other:?}"),
    };
    let with = "WITH <urn:g> ";
    for text in [
        "DELETE { ?s ?p ?o } WHERE { ?s ?p ?o }",
        "INSERT { ?s ?p _:b } USING <urn:h> WHERE { ?s ?p ?o }",
        "DELETE { ?s ?p ?o } INSERT { ?o ?p ?s } WHERE { ?s ?p ?o }",
    ] {
        assert!(Update::parse(text, None).is_ok(), "{text}");
        assert!(Update::parse(&format!("{with}{text}"), None).is_ok());
    }
    for text in [
        "DELETE { ?s ?p _:b } WHERE { ?s ?p ?o }",
        "DELETE { ?s ?p ?o } INSERT { ?s ?p } WHERE { ?s ?p ?o }",
        "INSERT { ?s ?p ?o }",
        "INSERT { ?s ?p ?o } DELETE { ?s ?p ?o } WHERE { ?s ?p ?o }",
    ] {
        let (position, message) = error(text);
        assert_eq!(
            error(&format!("{with}{text}")),
            (position + with.len(), message)
        );
    }
    for (text, position) in [
        ("INSERT DATA { <urn:s> <urn:p> 1 }", 7),
        ("DELETE DATA { <urn:s> <urn:p> 1 }", 7),
        ("DELETE WHERE { ?s ?p ?o }", 7),
        ("LOAD <urn:x>", 0),
    ] {
        assert!(Update::parse(text, None).is_ok(), "{text}");
        assert_eq!(error(&format!("{with}{text}")).0, with.len() + position);
    }
    assert!(
        error("WITH <urn:g> LOAD <urn:x>")
            .1
            .contains("DELETE or INSERT after WITH")
    );
}

#[test]
fn select_star_has_its_columns_in_order_of_appearance() {
    let s = parse("", Format::Turtle);
    let columns = |text: &str, bindings: Vec<(&str, Term)>| {
        let options = QueryOptions {
            bindings: bindings.into_iter().map(|(v, t)| (v.into(), t)).collect(),
            ..Default::default()
        };
        let json = sparql::query(&s, text, &options)
            .unwrap()
            .to_json()
            .unwrap();
        let (_, rest) = json.split_once("\"vars\":[").unwrap();
        rest.split_once(']').unwrap().0.replace('"', "")
    };
    for (text, expected) in [
        (
            "SELECT * { ?b ?a _:x OPTIONAL { ?c ?a ?d } ?d ?e ?b }",
            "b,a,c,d,e",
        ),
        (
            "SELECT * { { ?z ?y 1 } UNION { ?x ?y ?w } FILTER(?no) MINUS { ?z ?q ?r } VALUES (?w ?v) { (1 2) } }",
            "z,y,x,w,v",
        ),
        (
            "SELECT * { GRAPH ?g { ?a ?g ?b } SERVICE SILENT <urn:none> { ?a ?t ?b OPTIONAL { ?u ?s 1 } } BIND(1 AS ?i) }",
            "g,a,b,t,u,s,i",
        ),
        (
            "SELECT * { ?m ?l ?k { SELECT ?k (1 AS ?j) ?l { ?k ?l ?hidden } } { SELECT * { ?q ?m _:y } VALUES (?p ?q) { (1 2) } } }",
            "m,l,k,j,q,p",
        ),
        (
            "SELECT * { { { { ?d ?c 1 } ?b ?c 1 } ?a ?b ?d } }",
            "d,c,b,a",
        ),
    ] {
        assert_eq!(columns(text, vec![]), expected, "{text}");
    }
    let one = || Term::from_node_id("urn:one").unwrap();
    let text = "SELECT * { ?b ?a ?c }";
    assert_eq!(columns(text, vec![("z", one()), ("a", one())]), "b,a,c,z");
    let bound = |v: &str| {
        let options = QueryOptions {
            bindings: vec![("z".into(), one())],
            ..Default::default()
        };
        sparql::query(
            &s,
            &format!("SELECT * {{ {{ ?a ?b ?c }} BIND(1 AS ?{v}) }}"),
            &options,
        )
    };
    for v in ["z", "c"] {
        match bound(v) {
            Err(Error::QuerySyntax { message, .. }) => {
                assert!(message.contains("already in scope"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(bound("d").is_ok());
}

#[test]
fn local_names_are_read_as_in_turtle() {
    // What stands behind the prefix. A last dot ends the triple.
    let good = [
        ("", ""),
        ("a.b..c.", "a.b..c"),
        ("a\\.", "a."),
        ("a.\\..", "a.."),
        ("\\-a", "-a"),
        ("1a-\u{b7}", "1a-\u{b7}"),
        (":a:.", ":a:"),
        ("%4a%4A.%20.", "%4a%4A.%20"),
        ("\\%41\\_\\~\\@\\?\\#", "%41_~@?#"),
        ("_\u{e9}\u{300}", "_\u{e9}\u{300}"),
    ];
    for (written, name) in good {
        let triple = format!("PREFIX e: <urn:x:> <urn:s> <urn:p> e:{written} ");
        let end = if written.ends_with('.') && !written.ends_with("a\\.") {
            ""
        } else {
            "."
        };
        let data = parse(&format!("{triple}{end}"), Format::Turtle);
        let object = &data.edges()[0].1;
        assert_eq!(&**object, format!("urn:x:{name}"), "{written}");
        let ask = triple.replace("<urn:s>", "ASK { <urn:s>") + "}";
        let answer = sparql::query(&data, &ask, &QueryOptions::default()).unwrap();
        assert_eq!(answer.boolean(), Some(true), "{written}");
    }
    for written in [".a", "-a", "\u{300}", "\u{b7}"] {
        let triple = format!("PREFIX e: <urn:x:> <urn:s> <urn:p> e:{written} ");
        assert!(rdf::parse_dataset(&format!("{triple}."), Format::Turtle, None).is_err());
        let ask = triple.replace("<urn:s>", "ASK { <urn:s>") + "}";
        assert!(Query::parse(&ask, None).is_err(), "{written}");
    }
    let bad = [
        (
            "a%4",
            1,
            "invalid percent escape in a prefixed name",
            "'%' in a local name must start a %HH escape",
        ),
        (
            "%g0",
            0,
            "invalid percent escape in a prefixed name",
            "'%' in a local name must start a %HH escape",
        ),
        (
            "a.\\x",
            2,
            "invalid escape \\x in a prefixed name",
            "invalid escape in a local name",
        ),
        (
            "\\\u{e9}",
            0,
            "invalid escape \\\u{e9} in a prefixed name",
            "invalid escape in a local name",
        ),
        (
            "b\\",
            1,
            "unfinished escape in a prefixed name",
            "invalid escape in a local name",
        ),
    ];
    for (written, at, in_query, in_turtle) in bad {
        // The name comes after an escape of SPARQL, which is longer than its character.
        let before = "PREFIX e: <urn:x:> ASK { <urn:\\u0061> e:";
        match Query::parse(&format!("{before}{written}"), None) {
            Err(Error::QuerySyntax { position, message }) => {
                assert_eq!((position, &*message), (before.len() + at, in_query));
            }
            other => panic!("{written}: {other:?}"),
        }
        let before = "PREFIX e: <urn:x:>\ne:";
        match rdf::parse_dataset(&format!("{before}{written}"), Format::Turtle, None) {
            Err(Error::RdfSyntax {
                offset, message, ..
            }) => {
                assert_eq!((offset, &*message), (before.len() + at, in_turtle));
            }
            other => panic!("{written}: {:?}", other.map(|_| ())),
        }
    }
}

#[test]
fn results_have_a_json_form() {
    let s = parse(
        "<http://example.org/a> <http://example.org/p> \"q\\\"uote\"@en , _:b1 , \"1.5\"^^<http://www.w3.org/2001/XMLSchema#decimal> .",
        Format::Turtle,
    );
    let r = sparql::query(
        &s,
        "SELECT ?o ?none { ?s ?p ?o } ORDER BY ?o",
        &QueryOptions::default(),
    )
    .unwrap();
    let json = r.to_json().unwrap();
    assert!(json.starts_with("{\"head\":{\"vars\":[\"o\",\"none\"]},\"results\":{\"bindings\":[{\"o\":{\"type\":\"bnode\",\"value\":\"b"), "{json}");
    assert!(json.contains("{\"o\":{\"type\":\"literal\",\"value\":\"1.5\",\"datatype\":\"http://www.w3.org/2001/XMLSchema#decimal\"}}"), "{json}");
    assert!(
        json.ends_with(
            "{\"o\":{\"type\":\"literal\",\"value\":\"q\\\"uote\",\"xml:lang\":\"en\"}}]}}"
        ),
        "{json}"
    );
    let ask = sparql::query(&s, "ASK { ?s ?p \"x\" }", &QueryOptions::default()).unwrap();
    assert_eq!(ask.to_json().unwrap(), "{\"head\":{},\"boolean\":false}");
    let graph = sparql::query(
        &s,
        "CONSTRUCT { ?o ?p ?s } WHERE { ?s ?p ?o FILTER(isBlank(?o)) }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert!(graph.to_json().is_err());
    // A CONSTRUCT result becomes a snapshot under the RDF mapping.
    let t = graph.to_snapshot("constructed").unwrap();
    assert_eq!(t.edge_count(), 1);
    assert!(matches!(graph, QueryResult::Graph(ref ts) if ts.len() == 1));
}

#[test]
fn describe_gives_concise_bounded_descriptions() {
    let s = parse(DOC, Format::Turtle);
    let r = sparql::query(
        &s,
        "DESCRIBE <http://example.org/flu>",
        &QueryOptions::default(),
    )
    .unwrap();
    let triples = r.triples().unwrap();
    // flu's own triples (type, label, causedBy, two symptoms) and the symptoms' labels.
    assert_eq!(triples.len(), 7);
    assert!(
        triples
            .iter()
            .all(|t| t.subject().to_string() == format!("<{EX}flu>")
                || matches!(t.subject(), Term::BlankNode(_)))
    );
}

#[test]
fn graphs_of_results_keep_every_object() {
    for depth in [1, rdf::MAX_NESTING - 1, rdf::MAX_NESTING] {
        let object = format!(
            "{}<urn:o>{}",
            "<<( <urn:s> <urn:p> ".repeat(depth),
            " )>>".repeat(depth)
        );
        let s = parse(&format!("<urn:a> <urn:b> {object} .\n"), Format::NTriples);
        for q in [
            "CONSTRUCT WHERE { ?s ?p ?o }",
            "DESCRIBE <urn:a>",
            "DESCRIBE * { ?s ?p ?o }",
        ] {
            let r = sparql::query(&s, q, &QueryOptions::default()).unwrap();
            assert_eq!(r.triples().unwrap().len(), 1, "{depth}: {q}");
            let back = r.to_snapshot("back").unwrap();
            assert_eq!(back.content_digest(), s.content_digest(), "{depth}: {q}");
        }
        let insert = "INSERT { ?s <urn:c> ?o } WHERE { ?s ?p ?o }";
        let stats = sparql::update(&mut s.branch(), insert, &UpdateOptions::default()).unwrap();
        assert_eq!(stats.inserted, 1, "{depth}");
    }
    // "If any such instantiation produces a triple containing ... an illegal RDF construct, such
    // as a literal in subject or predicate position, then that triple is not included in the
    // output RDF graph" (section 16.2).
    let s = parse(
        "<urn:a> <urn:b> 'x' . <urn:a> <urn:b> _:c .",
        Format::Turtle,
    );
    for (template, triples) in [
        ("?o ?p ?s", 1),
        ("?s ?o ?s", 0),
        ("?s ?s ?o", 2),
        ("?s ?p ?none", 0),
    ] {
        let q = format!("CONSTRUCT {{ {template} }} WHERE {{ ?s ?p ?o }}");
        let r = sparql::query(&s, &q, &QueryOptions::default()).unwrap();
        assert_eq!(r.triples().unwrap().len(), triples, "{template}");
    }
}

#[test]
fn describe_all_covers_every_visible_variable() {
    let s = parse(DOC, Format::Turtle);
    let describe = |q: &str, params: &[(&str, &str)]| {
        let options = QueryOptions {
            bindings: params
                .iter()
                .map(|(v, n)| {
                    (
                        v.to_string(),
                        rdf::Iri::new(&format!("{EX}{n}")).unwrap().into(),
                    )
                })
                .collect(),
            ..Default::default()
        };
        let q = format!("PREFIX : <{EX}> DESCRIBE {q}");
        let r = sparql::query(&s, &q, &options).unwrap_or_else(|e| panic!("{q}: {e}"));
        let subjects: BTreeSet<String> = r
            .triples()
            .unwrap()
            .iter()
            .filter_map(|t| {
                t.subject()
                    .to_string()
                    .strip_prefix(&format!("<{EX}"))?
                    .strip_suffix('>')
                    .map(str::to_string)
            })
            .collect();
        subjects.into_iter().collect::<Vec<_>>().join(" ")
    };
    for (q, params, expected) in [
        ("* { VALUES ?x { :flu } }", &[][..], "flu"),
        ("* {} VALUES ?x { :flu }", &[], "flu"),
        ("* {}", &[("x", "flu")], "flu"),
        ("?x {}", &[("x", "flu")], "flu"),
        // The pattern, VALUES (with UNDEF, and a resource again) and parameters together.
        (
            "* { ?d :causedBy :rhino } VALUES (?d ?x) { (:cold :virus) (UNDEF :cold) }",
            &[("y", "orthomyxo")],
            "cold orthomyxo virus",
        ),
        // Not the variables of a subquery, of blank nodes or of an EXISTS pattern.
        ("* { { SELECT ?d { ?d :causedBy ?v } } }", &[], "cold flu"),
        ("* { [] :causedBy ?v }", &[], "virus"),
        (
            "* { ?v :partOf [] FILTER EXISTS { ?d :causedBy ?v } }",
            &[],
            "virus",
        ),
        // After grouping, only the grouped variables have a value.
        ("* { ?d :causedBy ?v } GROUP BY ?d", &[], "cold flu"),
        (
            "* { ?d :causedBy ?v } GROUP BY (?v AS ?w) VALUES ?x { :cold }",
            &[],
            "cold virus",
        ),
        ("* { ?d :causedBy ?v } HAVING (COUNT(*) > 1)", &[], ""),
    ] {
        assert_eq!(describe(q, params), expected, "{q}");
    }
}

// ----- the order of solutions -----

/// Random queries with every operator, whose variables meet often.
struct Queries<'r> {
    rng: &'r mut Rng,
    /// The variables that `BIND` has assigned: each one is new.
    assigned: usize,
}

impl Queries<'_> {
    fn var(&mut self) -> &'static str {
        self.rng.pick(&["?a", "?b", "?c", "?d"])
    }

    fn end(&mut self) -> &'static str {
        match self.rng.below(6) {
            0 => self.rng.pick(&["<urn:n0>", "<urn:n1>", "<urn:n2>"]),
            _ => self.var(),
        }
    }

    fn triple(&mut self) -> String {
        let (s, o) = (self.end(), self.end());
        let p = self.rng.pick(&["<urn:p>", "<urn:q>", "<urn:r>"]);
        match self.rng.below(12) {
            0 => format!("{s} ?v {o} . "),
            1 => format!("{s} {p}+ {o} . "),
            2 => format!("{s} {p}* {o} . "),
            3 => format!("{s} (<urn:p>|^<urn:q>) {o} . "),
            4 => format!("{s} !{p} {o} . "),
            5 => format!("{s} (<urn:p>/<urn:q>?)+ {o} . "),
            6 => format!("{s} {p} {o} {{| <urn:since> ?y |}} . "),
            7 => format!("<< {s} {p} {o} >> ?w ?y . "),
            _ => format!("{s} {p} {o} . "),
        }
    }

    fn expression(&mut self) -> String {
        let v = self.var();
        match self.rng.below(9) {
            0 => "RAND()".into(),
            1 => "STRUUID()".into(),
            2 => "BNODE()".into(),
            3 => format!("BNODE(STR({v}))"),
            4 => format!("COALESCE({v}, 'none')"),
            5 => format!("IF(isBLANK({v}), 'blank', STRLEN(STR({v})))"),
            6 => format!("TRIPLE({v}, <urn:p>, 1)"),
            _ => format!("STR({v})"),
        }
    }

    fn condition(&mut self, depth: usize) -> String {
        let (v, w) = (self.var(), self.var());
        match self.rng.below(9) {
            0 => format!("{v} != {w}"),
            1 => format!("isIRI({v})"),
            2 => format!("BOUND({v})"),
            3 => "RAND() < 0.7".into(),
            4 => format!("STR({v}) < STR({w})"),
            5 if depth > 0 => format!("NOT EXISTS {{ {} }}", self.group(depth - 1)),
            _ if depth > 0 => format!("EXISTS {{ {} }}", self.group(depth - 1)),
            _ => format!("{v} = {w} || isLITERAL({v})"),
        }
    }

    fn element(&mut self, depth: usize) -> String {
        let kind = self.rng.below(if depth > 0 { 14 } else { 6 });
        match kind {
            0..3 => self.triple(),
            3 => format!("FILTER({}) ", self.condition(depth)),
            4 => {
                self.assigned += 1;
                let name = self.assigned;
                format!("BIND({} AS ?x{name}) ", self.expression())
            }
            5 => {
                let (v, w) = [("?a", "?b"), ("?b", "?c"), ("?d", "?a")][self.rng.below(3)];
                format!(
                    "VALUES ({v} {w}) {{ (<urn:n0> UNDEF) (UNDEF 1) (<urn:n1> <urn:n0>) (UNDEF UNDEF) }} "
                )
            }
            6 | 7 => format!("OPTIONAL {{ {} }} ", self.group(depth - 1)),
            8 | 9 => {
                let (a, b) = (self.group(depth - 1), self.group(depth - 1));
                format!("{{ {a} }} UNION {{ {b} }} ")
            }
            10 => format!("MINUS {{ {} }} ", self.group(depth - 1)),
            11 => {
                let name = self.rng.pick(&["?g", "?g", "<urn:g>"]);
                format!("GRAPH {name} {{ {} }} ", self.group(depth - 1))
            }
            _ => {
                let group = self.group(depth - 1);
                let distinct = self.rng.pick(&["", "DISTINCT "]);
                let end =
                    self.rng
                        .pick(&["", "LIMIT 3", "LIMIT 4 OFFSET 2", "ORDER BY ?b LIMIT 5"]);
                format!("{{ SELECT {distinct}?a ?b {{ {group} }} {end} }} ")
            }
        }
    }

    fn group(&mut self, depth: usize) -> String {
        let first = self.triple();
        let more = (0..self.rng.below(3)).map(|_| self.element(depth));
        first + &more.collect::<String>()
    }

    fn query(&mut self) -> String {
        let group = self.group(2);
        let merge = self.rng.pick(&["", "", "", "FROM <urn:g> FROM <urn:h> "]);
        match self.rng.below(12) {
            0 => format!("ASK {merge}{{ {group} }}"),
            1 => format!(
                "SELECT ?a (COUNT(*) AS ?n) (SAMPLE(?b) AS ?s) {merge}{{ {group} }} GROUP BY ?a"
            ),
            2 => format!("SELECT DISTINCT ?a ?b {merge}{{ {group} }}"),
            3 => format!("SELECT * {merge}{{ {group} }} ORDER BY ?b"),
            4 | 5 => format!("SELECT * {merge}{{ {group} }} LIMIT 5 OFFSET 1"),
            6 => format!("CONSTRUCT {{ ?a <urn:to> [ <urn:of> ?b ] }} {merge}WHERE {{ {group} }}"),
            7 => format!("SELECT ?a ?b (BNODE() AS ?new) {merge}{{ {group} }} LIMIT 4"),
            _ => format!("SELECT * {merge}{{ {group} }}"),
        }
    }
}

/// Sixty quads over a few nodes in three graphs, with annotations.
fn dense_document(rng: &mut Rng) -> String {
    let nodes = ["<urn:n0>", "<urn:n1>", "<urn:n2>", "<urn:n3>", "_:x", "_:y"];
    let mut doc = String::new();
    for i in 0..60 {
        let (s, p) = (
            rng.pick(&nodes),
            rng.pick(&["<urn:p>", "<urn:q>", "<urn:r>"]),
        );
        let literal = rng.pick(&["1", "2", "\"n\"", "\"n\"@en"]);
        let o = if p == "<urn:r>" {
            literal
        } else {
            rng.pick(&nodes)
        };
        let note = if i % 5 == 0 {
            "{| <urn:since> 7 |}"
        } else {
            ""
        };
        doc += &match rng.below(6) {
            0 => format!("<urn:g> {{ {s} {p} {o} {note} }}\n"),
            1 => format!("<urn:h> {{ {s} {p} {o} {note} }}\n"),
            _ => format!("{s} {p} {o} {note} .\n"),
        };
    }
    doc
}

/// The rows (or triples) of a result as text, in their order.
fn in_order(r: &QueryResult) -> Vec<String> {
    let cell = |t: &Option<Term>| t.as_ref().map_or("-".into(), Term::to_string);
    match r {
        QueryResult::Solutions(s) => {
            let row = |r: &Vec<Option<Term>>| r.iter().map(cell).collect::<Vec<_>>().join(" ");
            s.rows().iter().map(row).collect()
        }
        QueryResult::Boolean(b) => vec![b.to_string()],
        QueryResult::Graph(g) => {
            let triple =
                |t: &sparql::Assertion| format!("{} {} {}", t.subject(), t.predicate(), t.object());
            g.iter().map(triple).collect()
        }
    }
}

/// 64-bit FNV-1a.
fn fnv(text: &str) -> u64 {
    let step = |h: u64, b: u8| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01B3);
    text.bytes().fold(0xCBF2_9CE4_8422_2325, step)
}

#[test]
fn the_order_of_solutions_is_the_one_of_evaluating_step_by_step() {
    // Digests of the ordered results of 100 queries each, with the values of RAND(), STRUUID() and
    // BNODE(). They were computed by the first evaluator, which made the table of all solutions
    // of every operator before the next one started.
    const DIGESTS: [u64; 20] = [
        0x53E30B9FE99816C6,
        0x521EF86544B470C9,
        0xE5A771ECC53ED6FC,
        0xE0A77BE9D2F2AFF9,
        0x98C3EAC5D4F837A2,
        0x2E1FB725EA6FA1AA,
        0x1D809D80AC29C765,
        0x87BF7BAC24DF2F95,
        0x5F75B5AD545ABA97,
        0x8D69D0CAD6399B88,
        0x509C3DB3D0C665DF,
        0xD2433FA65C17C93D,
        0x1CFF58199272C3A2,
        0x5BF2F3D43A84C91E,
        0xE6C5FFE8F040459A,
        0x11D9228E352DFF9B,
        0x79EB7AD6C210769F,
        0x1A0B668E925ADAED,
        0x2FDB1699777DA7DB,
        0xD1A1FC4C0528A32A,
    ];
    let options = QueryOptions {
        seed: 7,
        max_solutions: Some(200_000),
        ..Default::default()
    };
    let mut rng = Rng(269);
    let mut digests = Vec::new();
    let (mut rows, mut nonempty) = (0, 0);
    for _ in DIGESTS {
        let mut text = String::new();
        for i in 0..100 {
            let s = parse(&dense_document(&mut rng), Format::TriG);
            let mut queries = Queries {
                rng: &mut rng,
                assigned: 0,
            };
            let q = queries.query();
            let r = sparql::query(&s, &q, &options).unwrap_or_else(|e| panic!("{q}: {e}"));
            let r = in_order(&r);
            rows += r.len();
            nonempty += usize::from(!r.is_empty());
            text += &format!("{i}\n{}\n", r.join("\n"));
        }
        digests.push(fnv(&text));
    }
    assert!(
        rows > 25_000 && nonempty > 1_200,
        "{rows} rows of {nonempty} queries"
    );
    assert_eq!(digests, DIGESTS);
}

#[test]
fn stopping_early_gives_a_part_of_all_solutions() {
    let mut rng = Rng(2690);
    let options = QueryOptions {
        seed: 3,
        ..Default::default()
    };
    let mut nonempty = 0;
    for _ in 0..600 {
        let s = parse(&dense_document(&mut rng), Format::TriG);
        let group = Queries {
            rng: &mut rng,
            assigned: 0,
        }
        .group(2);
        let run = |q: &str| {
            let r = sparql::query(&s, q, &options);
            in_order(&r.unwrap_or_else(|e| panic!("{q}: {e}")))
        };
        let all = run(&format!("SELECT * {{ {group} }}"));
        nonempty += usize::from(!all.is_empty());
        for (offset, limit) in [
            (0, 1),
            (rng.below(4), 1 + rng.below(6)),
            (all.len() / 2, all.len()),
        ] {
            let part = run(&format!(
                "SELECT * {{ {group} }} LIMIT {limit} OFFSET {offset}"
            ));
            let expected: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
            assert_eq!(part, expected, "{group} LIMIT {limit} OFFSET {offset}");
        }
        let found = (!all.is_empty()).to_string();
        assert_eq!(run(&format!("ASK {{ {group} }}")), [found], "{group}");
        for (not, passes) in [("", !all.is_empty()), ("NOT ", all.is_empty())] {
            let q = format!("SELECT * {{ VALUES ?one {{ 1 }} FILTER {not}EXISTS {{ {group} }} }}");
            assert_eq!(run(&q).len(), usize::from(passes), "{q}");
        }
    }
    assert!(nonempty > 300, "{nonempty}");
}

// ----- updates against a model -----

fn digest_of_dataset(quads: &BTreeSet<String>) -> [u8; 32] {
    let doc: String = quads.iter().cloned().collect();
    let ds = rdf::parse_dataset(&doc, Format::NQuads, None).unwrap();
    rdf::from_dataset(&ds, None, "model")
        .unwrap()
        .content_digest()
}

fn nquads(s: &Snapshot) -> BTreeSet<String> {
    rdf::serialize(s, Format::NQuads, &Default::default())
        .unwrap()
        .lines()
        .map(|l| format!("{l}\n"))
        .collect()
}

/// A small deterministic generator (SplitMix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn ground_updates_equal_loading_the_resulting_dataset() {
    let subjects = [
        "<http://example.org/a>",
        "<http://example.org/b>",
        "<http://example.org/c>",
    ];
    let predicates = ["<http://example.org/p>", "<http://example.org/q>"];
    let objects = [
        "<http://example.org/a>",
        "<http://example.org/d>",
        "\"x\"",
        "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>",
    ];
    let graphs = ["", "<http://example.org/g1>", "<http://example.org/g2>"];
    let mut rng = Rng(20261222);
    let mut g = Graph::new_multi(true);
    let mut model: BTreeSet<String> = BTreeSet::new();
    for step in 0..80 {
        let n = 1 + rng.next() % 4;
        let mut quads = BTreeSet::new();
        let mut body = String::new();
        for _ in 0..n {
            let (s, p, o) = (
                rng.pick(&subjects),
                rng.pick(&predicates),
                rng.pick(&objects),
            );
            let gr = rng.pick(&graphs);
            if gr.is_empty() {
                quads.insert(format!("{s} {p} {o} .\n"));
                body.push_str(&format!("{s} {p} {o} . "));
            } else {
                quads.insert(format!("{s} {p} {o} {gr} .\n"));
                body.push_str(&format!("GRAPH {gr} {{ {s} {p} {o} }} "));
            }
        }
        let insert = !rng.next().is_multiple_of(3);
        let text = format!(
            "{} DATA {{ {body} }}",
            if insert { "INSERT" } else { "DELETE" }
        );
        let stats = sparql::update(&mut g, &text, &UpdateOptions::default())
            .unwrap_or_else(|e| panic!("{text}: {e}"));
        let mut changed = 0;
        for q in &quads {
            let did = if insert {
                model.insert(q.clone())
            } else {
                model.remove(q)
            };
            changed += usize::from(did);
        }
        assert_eq!(
            stats.inserted + stats.deleted,
            changed,
            "step {step}: {text}"
        );
        let snap = g.commit(&format!("step {step}"));
        assert_eq!(nquads(&snap), model, "step {step}: {text}");
        assert_eq!(
            snap.content_digest(),
            digest_of_dataset(&model),
            "step {step}"
        );
    }
}

const REIFIES: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies>";

fn reifies() -> &'static str {
    REIFIES
}

#[test]
fn updates_with_blank_nodes_and_annotations_follow_the_mapping() {
    let base = parse(DOC, Format::Turtle);
    let lines = nquads(&base);
    let reifier = lines
        .iter()
        .find(|l| l.contains(reifies()))
        .map(|l| l.split(' ').next().unwrap().to_string())
        .unwrap();
    let triple =
        "<<( <http://example.org/flu> <http://example.org/causedBy> <http://example.org/virus> )>>";
    let with = |extra: &str| -> String { lines.iter().cloned().collect::<String>() + extra };
    let without = |drop: &dyn Fn(&str) -> bool| -> String {
        lines.iter().filter(|l| !drop(l)).cloned().collect()
    };
    let cases: Vec<(&str, String)> = vec![
        (
            "PREFIX : <http://example.org/> INSERT DATA { :cold :symptom [ :label \"sneeze\" ] }",
            with(
                "<http://example.org/cold> <http://example.org/symptom> _:n .\n_:n <http://example.org/label> \"sneeze\" .\n",
            ),
        ),
        (
            "PREFIX : <http://example.org/> DELETE DATA { :flu :causedBy :virus }",
            without(&|l| {
                l == "<http://example.org/flu> <http://example.org/causedBy> <http://example.org/virus> .\n"
            }),
        ),
        (
            "DELETE { ?r ?p ?v } WHERE { ?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> ?t ; ?p ?v \
             FILTER(?p != <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies>) }",
            without(&|l| l.starts_with(&format!("{reifier} ")) && !l.contains(reifies())),
        ),
        (
            "INSERT { _:n <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> ?t ; <http://example.org/source> \"copy\" } \
             WHERE { ?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> ?t }",
            with(&format!(
                "_:n {} {triple} .\n_:n <http://example.org/source> \"copy\" .\n",
                reifies()
            )),
        ),
        (
            "PREFIX : <http://example.org/> DELETE WHERE { :flu :symptom ?b . ?b :label ?l }",
            without(&|l| {
                l.contains("symptom") || l.contains("\"fever\"") || l.contains("\"cough\"")
            }),
        ),
        ("CLEAR DEFAULT", String::new()),
        // The reifier that the first operation leaves is an annotation again after the second.
        (
            "PREFIX : <http://example.org/> DELETE DATA { :flu :causedBy :virus } ;
             INSERT DATA { :flu :causedBy :virus }",
            with(""),
        ),
        // The triple and its annotation, in another graph.
        (
            "MOVE DEFAULT TO <http://example.org/g>",
            lines
                .iter()
                .map(|l| l.replace(" .\n", " <http://example.org/g> .\n"))
                .collect(),
        ),
    ];
    for (text, expected) in &cases {
        let mut g = base.branch();
        sparql::update(&mut g, text, &UpdateOptions::default())
            .unwrap_or_else(|e| panic!("{text}: {e}"));
        let after = g.commit("after");
        let want = rdf::parse_dataset(expected, Format::NQuads, None).unwrap();
        let got = rdf::to_dataset(&after).unwrap();
        assert!(
            got.is_isomorphic(&want, &Default::default()).unwrap(),
            "{text}\nexpected\n{expected}\ngot\n{}",
            got.to_nquads()
        );
        // The workspace holds exactly what loading that dataset gives (stable labels,
        // annotations folded where they can be).
        let reloaded = rdf::from_dataset(&got, None, "reloaded").unwrap();
        assert_eq!(after.content_digest(), reloaded.content_digest(), "{text}");
    }
    // Deleting the annotated triple leaves its reifier as plain triples; a second reifier of
    // the same triple unfolds the annotation.
    for text in [cases[1].0, cases[3].0] {
        let mut g = base.branch();
        sparql::update(&mut g, text, &UpdateOptions::default()).unwrap();
        let s = g.commit("x");
        let rows = select(&s, &format!("SELECT ?r {{ ?r {} ?t }}", reifies()));
        assert!(!rows.is_empty(), "{text}");
        assert!(
            s.nodes().iter().any(|n| n.starts_with("<<(")),
            "{text}: the triple term is a node"
        );
    }
    // Moving graphs around.
    let mut g = base.branch();
    sparql::update(
        &mut g,
        "PREFIX : <http://example.org/> COPY DEFAULT TO :g ; MOVE :g TO :h ; ADD :h TO :k ; DROP GRAPH :h",
        &UpdateOptions::default(),
    )
    .unwrap();
    let s = g.commit("graphs");
    let named = rdf::to_dataset(&s).unwrap();
    assert_eq!(named.graph_names().len(), 1);
    assert_eq!(named.len(), 2 * rdf::to_dataset(&base).unwrap().len());
}

#[test]
fn an_update_changes_what_it_says_and_nothing_else() {
    let update = |g: &mut Graph, text: &str| {
        sparql::update(g, text, &UpdateOptions::default()).unwrap_or_else(|e| panic!("{text}: {e}"))
    };
    let none = || Vec::<(&str, Value)>::new();
    let mut g = Graph::new_multi(true);
    g.add_nodes(["urn:a", "urn:b", "urn:unused", "carol"])
        .unwrap();
    g.set_node_attr("urn:a", "v", 1).unwrap();
    g.add_parallel_edge("urn:a", "urn:b", Some("urn:p"), 42, none())
        .unwrap();
    // This edge is no triple.
    g.add_parallel_edge("urn:b", "carol", Some("knows"), 3, none())
        .unwrap();
    let start = g.commit("not only RDF");
    let one = "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>";
    let of_loading = |doc: &str| -> String {
        let nodes = parse(doc, Format::Turtle).nodes();
        nodes
            .iter()
            .find(|n| n.starts_with("_:"))
            .unwrap()
            .to_string()
    };
    let blank = of_loading("[] <urn:q> 1 .");
    let forget = format!("DELETE WHERE {{ ?b <urn:q> {one} }}");
    type Expected<'a> = (&'a str, Vec<&'a str>, Vec<&'a str>, Vec<[&'a str; 4]>);
    // An update, the nodes it adds and removes, and the edges it changes: ends and weights.
    let cases: Vec<Expected<'_>> = vec![
        (
            "INSERT DATA { [] <urn:q> 1 }",
            vec![one, &blank],
            vec![],
            vec![[&blank, one, "-", "1"]],
        ),
        // The edge between two nodes has the smallest weight of its triples.
        (
            "INSERT DATA { <urn:a> <urn:q> <urn:b> }",
            vec![],
            vec![],
            vec![["urn:a", "urn:b", "42", "1"]],
        ),
        (
            "DELETE DATA { <urn:a> <urn:q> <urn:b> }",
            vec![],
            vec![],
            vec![["urn:a", "urn:b", "1", "42"]],
        ),
        (
            "DELETE { <urn:a> ?p ?o } INSERT { <urn:a> ?p <urn:c> } WHERE { <urn:a> ?p ?o }",
            vec!["urn:c"],
            vec![],
            vec![["urn:a", "urn:b", "42", "-"], ["urn:a", "urn:c", "-", "1"]],
        ),
        // A node goes with its last triple, unless it has attributes.
        (
            "DELETE DATA { <urn:a> <urn:p> <urn:c> }",
            vec![],
            vec!["urn:c"],
            vec![["urn:a", "urn:c", "1", "-"]],
        ),
        (
            &forget,
            vec![],
            vec![one, &blank],
            vec![[&blank, one, "1", "-"]],
        ),
    ];
    let mut before = start.clone();
    for (text, added, removed, edges) in cases {
        update(&mut g, text);
        let after = g.commit(text);
        let d = diff(&before, &after).unwrap();
        let strings = |ids: &[std::sync::Arc<str>]| -> Vec<String> {
            ids.iter().map(|id| id.to_string()).collect()
        };
        assert_eq!(strings(&d.added_nodes), added, "{text}");
        assert_eq!(strings(&d.removed_nodes), removed, "{text}");
        let show = |w: Option<u64>| w.map_or("-".into(), |w| w.to_string());
        let mut changed: Vec<[String; 4]> = Vec::new();
        for (u, v, before, after) in (d.added_edges.iter().map(|(u, v, w)| (u, v, None, Some(*w))))
            .chain(
                d.removed_edges
                    .iter()
                    .map(|(u, v, w)| (u, v, Some(*w), None)),
            )
            .chain(
                d.weight_changes
                    .iter()
                    .map(|(u, v, a, b)| (u, v, Some(*a), Some(*b))),
            )
        {
            changed.push([u.to_string(), v.to_string(), show(before), show(after)]);
        }
        changed.sort();
        assert_eq!(changed, edges, "{text}");
        assert!(d.node_attr_changes.is_empty(), "{text}");
        // As many parallel edges as edges, because each of them has or gets one triple only.
        assert_eq!(d.edge_attr_changes.len(), edges.len(), "{text}");
        // The version can be written and read again.
        let copy = Snapshot::from_bytes(&after.to_bytes()).unwrap();
        assert_eq!(copy.content_digest(), after.content_digest(), "{text}");
        before = after;
    }
}

/// Attributes that no annotation can stand for.
fn tags() -> Vec<(&'static str, Value)> {
    vec![("tags", Value::from(vec![Value::Int(1)]))]
}

#[test]
fn blank_nodes_with_more_than_rdf_keep_their_labels() {
    let doc = "<urn:a> <urn:p> [ <urn:q> \"1\" , [ <urn:p> \"2\" ] ] .";
    let update = "INSERT { ?x <urn:q> <urn:a> } WHERE { <urn:a> <urn:p> ?x }";
    let document = parse(doc, Format::Turtle);
    let grown = |g: &mut Graph| {
        sparql::update(g, update, &UpdateOptions::default()).unwrap();
        g.commit("grown")
    };
    let end = |s: &Snapshot, u: &str| s.neighbors(u).unwrap()[0].0.to_string();
    let x = end(&document, "urn:a");
    let nodes = document.nodes();
    let y = nodes.iter().find(|n| n.starts_with("_:") && ***n != *x);
    let y = y.unwrap().to_string();
    // Nothing but RDF: the labels of loading the result.
    let result = parse(&doc.replace("\"1\"", "\"1\" , <urn:a>"), Format::Turtle);
    let s = grown(&mut document.branch());
    assert_eq!(s.content_digest(), result.content_digest());
    assert!(!s.has_node(&x) && !s.has_node(&y));
    // Something else at one of the two blank nodes, at a triple, or in a triple term.
    type Add<'a> = &'a dyn Fn(&mut Graph) -> chronograph_core::Result<()>;
    let term = format!("<<( {x} <urn:p> \"1\" )>>");
    let additions: [(&str, Add<'_>); 6] = [
        ("attribute", &|g| g.set_node_attr(&y, "v", 1)),
        ("weight", &|g| {
            g.set_parallel_edge(&x, "\"1\"", "urn:q", 7, Vec::<(&str, Value)>::new())
        }),
        ("attributes of a triple", &|g| {
            g.set_parallel_edge(&x, "\"1\"", "urn:q", 1, tags())
        }),
        ("edge that is no triple", &|g| {
            g.add_parallel_edge(&y, "urn:a", Some("knows"), 1, tags())
                .map(|_| ())
        }),
        ("triple term without a triple", &|g| g.add_node(&term)),
        ("name of a graph of such edges", &|g| {
            let key = format!("knows {x}");
            g.add_parallel_edge("urn:a", "urn:a", Some(&key), 1, tags())
                .map(|_| ())
        }),
    ];
    for (name, add) in additions {
        let mut g = document.branch();
        add(&mut g).unwrap();
        let before = g.commit(name);
        let d = diff(&before, &grown(&mut g)).unwrap();
        let added: Vec<_> = d
            .added_edges
            .iter()
            .map(|(u, v, w)| (&**u, &**v, *w))
            .collect();
        assert_eq!(added, [(&*x, "urn:a", 1)], "{name}");
        // The edge and its triple.
        assert_eq!(
            (d.len(), d.edge_attr_changes.len()),
            (2, 1),
            "{name}: {d:?}"
        );
    }
}

#[test]
fn a_reifier_with_more_than_rdf_stays_a_node() {
    let doc = format!("_:r {REIFIES} <<( <urn:a> <urn:p> <urn:b> )>> ; <urn:q> \"note\" .");
    let document = parse(&doc, Format::Turtle);
    let r = document
        .nodes()
        .iter()
        .find(|n| n.starts_with("_:"))
        .unwrap()
        .to_string();
    let assert_triple = "INSERT DATA { <urn:a> <urn:p> <urn:b> }";
    let options = UpdateOptions::default();
    // The note becomes an attribute of the triple as soon as that is asserted.
    let mut g = document.branch();
    sparql::update(&mut g, assert_triple, &options).unwrap();
    let s = g.commit("folded");
    let edge = s.parallel_edge("urn:a", "urn:b", "urn:p").unwrap();
    assert_eq!(edge.attrs.get("urn:q"), Some(&Value::from("note")));
    assert_eq!(s.nodes().len(), 2);
    // An attribute has no attributes and no weight, so what has them stays what it is.
    type Add<'a> = &'a dyn Fn(&mut Graph) -> chronograph_core::Result<()>;
    let note = "\"note\"";
    let additions: [Add<'_>; 3] = [
        &|g| g.set_node_attr(&r, "v", 1),
        &|g| g.set_parallel_edge(&r, note, "urn:q", 7, Vec::<(&str, Value)>::new()),
        &|g| g.set_parallel_edge(&r, note, "urn:q", 1, tags()),
    ];
    for (i, add) in additions.into_iter().enumerate() {
        let mut g = document.branch();
        add(&mut g).unwrap();
        let before = g.commit("more");
        sparql::update(&mut g, assert_triple, &options).unwrap();
        let after = g.commit("asserted");
        let edge = after.parallel_edge("urn:a", "urn:b", "urn:p").unwrap();
        assert!(edge.attrs.is_empty(), "{i}");
        let d = diff(&before, &after).unwrap();
        assert!(
            d.removed_nodes.is_empty() && d.removed_edges.is_empty(),
            "{i}"
        );
        assert!(
            d.node_attr_changes.is_empty() && d.weight_changes.is_empty(),
            "{i}"
        );
        assert_eq!(d.edge_attr_changes.len(), 1, "{i}");
    }

    // Neither does an annotation replace other attributes of its triple, nor do these disappear with
    // the triple.
    let doc = format!(
        "<urn:a> <urn:p> <urn:b> . <urn:c> <urn:about> _:r .
         _:r {REIFIES} <<( <urn:a> <urn:p> <urn:b> )>> ; <urn:q> \"note\" ."
    );
    let forget = "DELETE WHERE { <urn:c> <urn:about> ?r }";
    for tagged in [false, true] {
        let mut g = parse(&doc, Format::Turtle).branch();
        if tagged {
            g.set_parallel_edge("urn:a", "urn:b", "urn:p", 1, tags())
                .unwrap();
        }
        g.commit("about");
        sparql::update(&mut g, forget, &options).unwrap();
        let s = g.commit("forgotten");
        let edge = s.parallel_edge("urn:a", "urn:b", "urn:p").unwrap();
        let keys: Vec<&str> = edge.attrs.keys().map(|k| &**k).collect();
        assert_eq!(keys, [if tagged { "tags" } else { "urn:q" }]);
        assert_eq!(s.nodes().iter().any(|n| n.starts_with("_:")), tagged);
        let delete = sparql::update(&mut g, "DELETE DATA { <urn:a> <urn:p> <urn:b> }", &options);
        match delete {
            Err(Error::InvalidArgument(e)) if tagged => assert!(e.contains("\"tags\""), "{e}"),
            r => assert!(r.is_ok() && !tagged, "{r:?}"),
        }
        assert_eq!(g.has_uncommitted_edits(), !tagged);
    }
}

/// A quad of a template: variables, blank nodes, terms in the syntax of N-Triples and triple terms
/// of these, and the name of the graph, empty for the default graph.
type Template = [&'static str; 4];

/// Patterns with templates for `DELETE` and `INSERT`.
const PATTERNS: &[(&str, &[Template], &[Template])] = &[
    (
        "?s ?p ?o",
        &[
            ["?s", "?p", "?o", ""],
            ["?s", "?p", "\"1\"", ""],
            ["?s", "<urn:p>", "?o", ""],
        ],
        &[
            ["?s", "<urn:q>", "_:n", ""],
            ["_:n", "<urn:p>", "?o", ""],
            ["_:n", "<urn:p>", "\"1\"", ""],
            ["_:n", "<urn:p>", "_:m", ""],
            ["_:m", "<urn:p>", "_:n", ""],
            ["?s", "<urn:p>", "\"1\"", ""],
            ["?o", "<urn:q>", "?s", ""],
            ["?s", "?p", "?o", ""],
            ["?s", "?p", "?o", "<urn:g>"],
            // An annotation of the triple, and new blank nodes inside a triple term.
            ["_:n", REIFIES, "<<( ?s ?p ?o )>>", ""],
            ["_:n", "<urn:q>", "\"note\"", ""],
            ["?s", "<urn:q>", "<<( _:n <urn:p> _:m )>>", ""],
        ],
    ),
    // Annotations and reified triples, written as such.
    (
        "?s ?p ?o ~ ?r {| ?q ?z |}",
        &[
            ["?s", "?p", "?o", ""],
            ["?r", REIFIES, "<<( ?s ?p ?o )>>", ""],
            ["?r", "?q", "?z", ""],
        ],
        &[
            ["?r", "?q", "?s", ""],
            ["_:n", REIFIES, "<<( ?s ?p ?o )>>", ""],
            ["_:n", "?q", "?z", ""],
            ["?r", REIFIES, "<<( ?r ?q ?z )>>", ""],
            ["?s", "<urn:q>", "\"noted\"", ""],
        ],
    ),
    (
        "<< ?s ?p ?o ~ ?r >> .",
        &[
            ["?s", "?p", "?o", ""],
            ["?r", REIFIES, "<<( ?s ?p ?o )>>", ""],
        ],
        &[
            ["?s", "?p", "?o", ""],
            ["?s", "?p", "?r", ""],
            ["?r", "<urn:q>", "\"note\"", ""],
            ["?r", REIFIES, "<<( ?o ?p ?s )>>", ""],
            ["?r", REIFIES, "<<( ?s ?p ?o )>>", "<urn:g>"],
        ],
    ),
    (
        "GRAPH ?g { ?s ?p ?o }",
        &[["?s", "?p", "?o", "?g"], ["?s", "?p", "?o", ""]],
        &[
            ["?s", "?p", "?o", ""],
            ["?g", "<urn:p>", "\"1\"", "?g"],
            ["<urn:a>", "<urn:p>", "<urn:b>", "?g"],
            ["?g", "<urn:q>", "?s", ""],
            ["_:n", "<urn:p>", "?o", "?g"],
        ],
    ),
    (
        "?s ?p ?o . ?o ?q ?x",
        &[["?s", "?p", "?o", ""], ["?o", "?q", "?x", ""]],
        &[
            ["?x", "<urn:p>", "?s", ""],
            ["?s", "?q", "_:n", ""],
            ["?o", "<urn:q>", "\"2\"", ""],
        ],
    ),
    (
        "?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> ?t . ?r ?p ?o",
        &[["?r", "?p", "?o", ""], ["?r", REIFIES, "?t", ""]],
        &[
            ["_:n", REIFIES, "?t", ""],
            ["_:n", "<urn:q>", "\"copy\"", ""],
            ["_:n", "<urn:p>", "\"1\"", ""],
            ["?r", "<urn:p>", "\"more\"", ""],
            ["?r", "<urn:q>", "\"note\"", ""],
            ["<urn:a>", "<urn:q>", "?r", ""],
            ["?r", "<urn:q>", "<urn:a>", ""],
            ["?r", "?p", "?o", "<urn:g>"],
            ["<urn:a>", "<urn:p>", "?t", ""],
        ],
    ),
    (
        "GRAPH ?g { ?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> ?t . ?r ?p ?o }",
        &[["?r", "?p", "?o", "?g"], ["?r", REIFIES, "?t", "?g"]],
        &[
            ["_:n", REIFIES, "?t", "?g"],
            ["_:n", "<urn:q>", "\"copy\"", "?g"],
            ["?r", "?p", "?o", ""],
            ["?r", REIFIES, "?t", ""],
        ],
    ),
    (
        "?s ?p ?o BIND(BNODE() AS ?n) BIND(BNODE('k') AS ?m)",
        &[["?s", "?p", "?o", ""]],
        &[
            ["?n", "<urn:p>", "\"1\"", ""],
            ["?s", "?p", "?o", "?n"],
            ["<urn:a>", "<urn:p>", "<urn:b>", "?n"],
            ["?n", "<urn:p>", "?m", ""],
            ["?m", "<urn:p>", "?n", "?n"],
            ["_:n", "<urn:p>", "?n", ""],
        ],
    ),
    (
        "<urn:a> <urn:p> ?o",
        &[["<urn:a>", "<urn:p>", "?o", ""]],
        &[
            ["_:n", "<urn:p>", "?o", ""],
            ["?o", "<urn:p>", "_:n", ""],
            ["_:n", "<urn:p>", "\"1\"", ""],
        ],
    ),
    // `INSERT DATA` and `DELETE DATA`.
    (
        "",
        &[
            ["<urn:a>", "<urn:p>", "<urn:a>", ""],
            ["<urn:a>", "<urn:p>", "\"1\"", ""],
            ["<urn:b>", "<urn:p>", "<urn:a>", ""],
            ["<urn:a>", "<urn:q>", "\"2\"", "<urn:g>"],
        ],
        &[
            ["<urn:a>", "<urn:p>", "<urn:a>", ""],
            ["<urn:a>", "<urn:p>", "\"1\"", ""],
            ["<urn:b>", "<urn:p>", "<urn:a>", ""],
            ["_:n", "<urn:p>", "\"1\"", ""],
            ["_:n", "<urn:p>", "_:m", ""],
            ["_:m", "<urn:p>", "_:n", ""],
            ["_:n", "<urn:q>", "<urn:a>", "<urn:g>"],
            ["_:n", REIFIES, "<<( <urn:a> <urn:p> \"1\" )>>", ""],
            ["_:n", "<urn:q>", "<<( _:m <urn:p> <urn:a> )>>", ""],
        ],
    ),
];

/// Triples about `c`, one of them with an annotation, and the graph that they are in. If `c`, `d` and `r`
/// are blank nodes, `r` is no node of a snapshot, and `c` is the object, the subject, the name of the
/// graph or inside a triple term. A dataset can have any number of these structures, all alike.
fn annotated(shape: usize, [c, d, r]: [&str; 3]) -> (String, Vec<String>) {
    let (annotated, more) = [
        (format!("<urn:a> <urn:p> {c}"), None),
        (
            format!("{c} <urn:p> \"1\""),
            Some(format!("<urn:b> <urn:q> {c}")),
        ),
        (format!("{c} <urn:p> {d}"), Some(format!("{d} <urn:q> {c}"))),
        ("<urn:a> <urn:p> <urn:b>".to_string(), None),
        (format!("<urn:a> <urn:q> <<( <urn:b> <urn:p> {c} )>>"), None),
    ][shape]
        .clone();
    let reifier = [
        format!("{r} {REIFIES} <<( {annotated} )>>"),
        format!("{r} <urn:q> \"note\""),
    ];
    let triples = [annotated].into_iter().chain(more).chain(reifier);
    let graph = if shape == 3 { c } else { "" };
    (graph.to_string(), triples.collect())
}

/// How many shapes [`annotated`] knows.
const ANNOTATED: usize = 5;

/// The structure number `i` of such a shape as a document.
fn annotated_document(shape: usize, i: usize) -> String {
    let names = ["c", "d", "r"].map(|n| format!("_:{n}{i}"));
    let (graph, triples) = annotated(shape, [&names[0], &names[1], &names[2]]);
    let lines = triples.iter().map(|t| format!("{t} {graph} .\n"));
    lines.collect()
}

/// A dataset with blank nodes in every position, reifiers, and structures that are alike.
fn random_document(rng: &mut Rng) -> String {
    let node = |rng: &mut Rng| {
        rng.pick(&[
            "<urn:a>", "<urn:b>", "_:x", "_:y", "_:z", "_:u", "_:v", "_:w",
        ])
    };
    let graph = |rng: &mut Rng| rng.pick(&["", "", "", "<urn:g>", "_:x", "_:g"]);
    let mut doc = String::new();
    for _ in 0..2 + rng.below(8) {
        let (s, p, g) = (node(rng), rng.pick(&["<urn:p>", "<urn:q>"]), graph(rng));
        let any = node(rng);
        let o = rng.pick(&["\"1\"", "\"2\"", "<urn:a>", any]);
        doc += &format!("{s} {p} {o} {g} .\n");
        if rng.below(3) == 0 {
            // A reifier of this triple or, now and then, of one that nobody asserts.
            let r = rng.pick(&["_:r", "_:s", "_:t", "_:x", "<urn:r>"]);
            let s = if rng.below(4) == 0 { node(rng) } else { s };
            let g = if rng.below(5) == 0 { graph(rng) } else { g };
            doc += &format!("{r} {REIFIES} <<( {s} {p} {o} )>> {g} .\n");
            if rng.below(4) > 0 {
                doc += &format!("{r} <urn:q> \"note\" {g} .\n");
            }
        }
    }
    let shape = rng.below(8 + ANNOTATED);
    for i in 0..1 + rng.below(4) {
        doc += &match shape {
            0 => format!("_:c{i} <urn:p> \"1\" .\n"),
            1 => format!("_:c{i} <urn:p> _:d{i} .\n"),
            2 => format!("<urn:a> <urn:p> <urn:b> _:c{i} .\n"),
            3 => format!("_:c{i} <urn:p> _:d{i} .\n_:d{i} <urn:p> _:c{i} .\n"),
            4..8 => String::new(),
            _ => annotated_document(shape - 8, i),
        };
    }
    doc
}

type Quads = BTreeSet<Quad>;

/// A random update, and the quads that it deletes and inserts in `s`, whose dataset is `quads`:
/// `None` if its pattern reads something that is not RDF.
fn random_update(rng: &mut Rng, s: &Snapshot, quads: &Quads) -> (String, Option<(Quads, Quads)>) {
    let iri = |id: &str| (!id.is_empty()).then(|| Term::iri(id).unwrap());
    if rng.below(8) == 0 {
        let kind = rng.pick(&["ADD", "COPY", "MOVE", "CLEAR"]);
        let (from, to) = (rng.pick(&["", "urn:g"]), rng.pick(&["", "urn:g", "urn:h"]));
        let of = |g: &str| {
            let name = iri(g);
            quads.iter().filter(move |q| q.graph() == name.as_ref())
        };
        let name = |g: &str| match g {
            "" => "DEFAULT".to_string(),
            g => format!("GRAPH <{g}>"),
        };
        if kind == "CLEAR" {
            let text = format!("CLEAR SILENT {}", name(from));
            return (text, Some((of(from).cloned().collect(), Quads::new())));
        }
        let text = format!("{kind} SILENT {} TO {}", name(from), name(to));
        let (mut deleted, mut inserted) = (Quads::new(), Quads::new());
        if from != to && (from.is_empty() || of(from).next().is_some()) {
            deleted.extend(of(to).filter(|_| kind != "ADD").cloned());
            deleted.extend(of(from).filter(|_| kind == "MOVE").cloned());
            for q in of(from) {
                let (s, p, o) = (
                    q.subject().clone(),
                    q.predicate().clone(),
                    q.object().clone(),
                );
                inserted.insert(Quad::new(s, p, o, iri(to)).unwrap());
            }
        }
        return (text, Some((deleted, inserted)));
    }
    let (pattern, delete, insert) = PATTERNS[rng.below(PATTERNS.len())];
    let mut choose = |from: &[Template], most: usize| -> Vec<Template> {
        let n = rng.below(most + 1);
        (0..n).map(|_| from[rng.below(from.len())]).collect()
    };
    let (mut delete, insert) = (choose(delete, 2), choose(insert, 3));
    let data = pattern.is_empty();
    if data && !insert.is_empty() {
        delete.clear();
    }
    let (offset, limit) = (rng.below(4), 1 + rng.below(3));
    let group = format!("{{ SELECT * {{ {pattern} }} OFFSET {offset} LIMIT {limit} }}");
    // The solutions come from a query, which other tests compare with rdflib.
    let query = if data {
        "SELECT * {}".to_string()
    } else {
        format!("SELECT * {{ {group} }}")
    };
    let solutions = sparql::query(s, &query, &QueryOptions::default()).ok();
    let instances = |templates: &[Template]| -> Option<Quads> {
        let rows = solutions.as_ref()?.solutions().unwrap();
        let mut out = Quads::new();
        for i in 0..rows.len() {
            let simple = |t: &str| match t.split_at(1) {
                ("?", name) => rows.get(i, name).cloned(),
                ("_", _) => Some(Term::blank(&format!("new-{i}-{}", &t[2..])).unwrap()),
                ("<", _) => iri(&t[1..t.len() - 1]),
                _ => Some(Term::from_node_id(t).unwrap()),
            };
            let value = |t: &str| {
                let Some(parts) = t.strip_prefix("<<( ") else {
                    return simple(t);
                };
                let mut parts = parts.split(' ').map(simple);
                let mut next = || parts.next().unwrap();
                match (next(), next(), next()) {
                    (Some(s), Some(Term::Iri(p)), Some(o)) => {
                        Triple::new(s, p, o).ok().map(Term::from)
                    }
                    _ => None,
                }
            };
            for [s, p, o, g] in templates {
                let graph = if g.is_empty() { None } else { value(g) };
                if let (Some(s), Some(Term::Iri(p)), Some(o)) = (value(s), value(p), value(o))
                    && (g.is_empty() || graph.is_some())
                {
                    out.extend(Quad::new(s, p, o, graph));
                }
            }
        }
        Some(out)
    };
    let texts = |templates: &[Template]| -> String {
        let quad = |[s, p, o, g]: &Template| match *g {
            "" => format!("{s} {p} {o} . "),
            g => format!("GRAPH {g} {{ {s} {p} {o} }} "),
        };
        templates.iter().map(quad).collect()
    };
    let text = match (data, delete.is_empty()) {
        (true, true) => format!("INSERT DATA {{ {}}}", texts(&insert)),
        (true, false) => format!("DELETE DATA {{ {}}}", texts(&delete)),
        _ => format!(
            "DELETE {{ {}}} INSERT {{ {}}} WHERE {{ {group} }}",
            texts(&delete),
            texts(&insert)
        ),
    };
    let effect = instances(&delete).zip(instances(&insert));
    (text, effect)
}

/// The ends and the key of a parallel edge.
type EdgeId = [String; 3];

fn edge_id(q: &Quad) -> EdgeId {
    let graph = q
        .graph()
        .map_or(String::new(), |g| format!(" {}", g.to_node_id()));
    let key = q.predicate().as_str().to_string() + &graph;
    [q.subject().to_node_id(), q.object().to_node_id(), key]
}

/// The dataset of a version, and what RDF does not see of it.
#[derive(Debug, Default)]
struct Held {
    quads: Quads,
    attributes: BTreeMap<String, String>,
    /// Weights other than 1.
    weights: BTreeMap<EdgeId, u64>,
    /// Edges that are no triples, and triples with attributes that are no annotation.
    foreign: BTreeMap<EdgeId, String>,
    /// Nodes without an edge.
    lonely: BTreeSet<String>,
}

impl Held {
    fn of(s: &Snapshot) -> Held {
        let mut held = Held::default();
        // The triples alone, which can be read as RDF.
        let mut pure = Graph::new_multi(true);
        for n in s.nodes() {
            let attrs = s.node_attrs(&n).unwrap();
            if !attrs.is_empty() {
                held.attributes.insert(n.to_string(), format!("{attrs:?}"));
            }
            if s.out_degree(&n).unwrap() + s.in_degree(&n).unwrap() == 0 {
                held.lonely.insert(n.to_string());
            }
        }
        for e in s.parallel_edges().unwrap() {
            let id = [e.u.to_string(), e.v.to_string(), e.key.to_string()];
            let triple = e.key.contains(':')
                && Term::from_node_id(&e.u).is_ok_and(|t| t.is_resource())
                && Term::from_node_id(&e.v).is_ok();
            let annotated = !e.attrs.values().any(|v| matches!(v, Value::List(_)));
            if e.weight != 1 {
                held.weights.insert(id.clone(), e.weight);
            }
            if !triple || !annotated {
                held.foreign.insert(id, format!("{:?}", e.attrs));
            }
            if triple {
                for n in [&e.u, &e.v] {
                    if !pure.has_node(n) {
                        pure.add_node(n).unwrap();
                    }
                }
                let attrs = e.attrs.iter().filter(|_| annotated);
                let attrs = attrs.map(|(k, v)| (k.clone(), v.clone()));
                pure.add_parallel_edge(&e.u, &e.v, Some(&e.key), 1, attrs)
                    .unwrap();
            }
        }
        let dataset = rdf::to_dataset(&pure.commit("")).unwrap();
        held.quads = dataset.into_quads().into_iter().collect();
        held
    }

    /// The blank nodes that `quads` connect with something here that RDF does not see.
    fn tied(&self, quads: &Quads) -> BTreeSet<String> {
        let blanks = |text: &str| -> BTreeSet<String> {
            let words = text.split(' ').filter(|w| w.starts_with("_:"));
            words.map(str::to_string).collect()
        };
        let nodes = self.attributes.keys().chain(&self.lonely).cloned();
        let edges = self.weights.keys().chain(self.foreign.keys());
        let texts = nodes.chain(edges.map(|id| id.join(" ")));
        let mut tied: BTreeSet<String> = texts.flat_map(|t| blanks(&t)).collect();
        loop {
            let quads = quads.iter().map(|q| blanks(&q.to_nquads()));
            let more = quads.filter(|b| !b.is_disjoint(&tied) && !b.is_subset(&tied));
            let more: Vec<String> = more.flatten().collect();
            if more.is_empty() {
                return tied;
            }
            tied.extend(more);
        }
    }
}

/// Adds what RDF does not see: attributes and weights here and there and nodes without triples;
/// with `foreign` also edges that are no triples, and attributes that no literal can stand for.
fn add_other_data(rng: &mut Rng, g: &mut Graph, foreign: bool) {
    let s = g.commit("so far");
    let (nodes, edges) = (s.nodes(), s.parallel_edges().unwrap());
    for n in &nodes {
        if rng.below(5) == 0 {
            g.set_node_attr(n, "rank", rng.below(9) as i64).unwrap();
        }
    }
    for e in &edges {
        let attrs: Vec<(&str, Value)> = match rng.below(20) {
            0 if foreign => vec![("tags", Value::from(vec![Value::Int(1)]))],
            _ => e.attrs.iter().map(|(k, v)| (&**k, v.clone())).collect(),
        };
        let weight = [0, 2, 42, u64::MAX, e.weight, e.weight][rng.below(16).min(5)];
        g.set_parallel_edge(&e.u, &e.v, &e.key, weight, attrs)
            .unwrap();
    }
    if rng.below(3) == 0 {
        let id = rng.pick(&["urn:unused", "carol", "_:lonely", "\"text\""]);
        if !g.has_node(id) {
            g.add_node(id).unwrap();
        }
        if foreign && !nodes.is_empty() {
            let n = &nodes[rng.below(nodes.len())];
            let since: &[(&str, Value)] = &[("since", Value::Int(1))];
            let attrs = since[rng.below(2)..].to_vec();
            // (Unless there is one already.)
            let _ = g.add_parallel_edge(n, id, Some("knows"), 3, attrs);
        }
    }
    if foreign && rng.below(6) == 0 && !nodes.is_empty() {
        // The key of a triple, but not its ends.
        let n = &*nodes[rng.below(nodes.len())];
        let (s, o) = [("bad id", n), (n, "bad id"), ("\"text\"", n)][rng.below(3)];
        for id in [s, o] {
            if !g.has_node(id) {
                g.add_node(id).unwrap();
            }
        }
        let attrs: &[(&str, Value)] = &[("since", Value::Int(1))];
        let _ = g.add_parallel_edge(s, o, Some("urn:p"), 1, attrs[rng.below(2)..].to_vec());
    }
}

/// Runs random updates on a random workspace. After each one it holds the dataset that the
/// deleted and inserted quads give, and everything that RDF does not see is as it was. Without such
/// data, it holds exactly what loading that dataset gives.
fn check_random_updates(seed: u64, steps: usize, mixed: bool) -> usize {
    let mut rng = Rng(seed);
    let mut g = parse(&random_document(&mut rng), Format::NQuads).branch();
    let mut changes = 0;
    for step in 0..steps {
        if mixed && step % 3 == 0 {
            // (Patterns that read foreign data are errors, so most workspaces have none.)
            add_other_data(&mut rng, &mut g, seed.is_multiple_of(4));
        }
        let before = g.commit("before");
        let held = Held::of(&before);
        let (text, effect) = random_update(&mut rng, &before, &held.quads);
        let lines = |quads: &Quads| quads.iter().map(Quad::to_nquads).collect::<String>();
        let shown = || format!("seed {seed}, step {step}: {text}\n{held:#?}");
        let result = sparql::update(&mut g, &text, &UpdateOptions::default());
        let stats = match (&effect, result) {
            (Some(_), Ok(stats)) => stats,
            (None, Ok(_)) => continue,
            // An error comes from data that is not RDF, and changes nothing.
            (_, Err(e)) => {
                assert!(!held.foreign.is_empty(), "{e}\n{}", shown());
                assert!(!g.has_uncommitted_edits(), "{}", shown());
                continue;
            }
        };
        let (deleted, inserted) = effect.unwrap();
        let mut expected: Quads = held.quads.difference(&deleted).cloned().collect();
        expected.extend(inserted);
        let gone: Quads = held.quads.difference(&expected).cloned().collect();
        let added = expected.difference(&held.quads).count();
        assert_eq!(
            (stats.deleted, stats.inserted),
            (gone.len(), added),
            "{}",
            shown()
        );
        // (An equal blank node in the place of another one is no edit.)
        let changed = !gone.is_empty() || added > 0;
        assert!(changed || !g.has_uncommitted_edits(), "{}", shown());
        changes += usize::from(changed);

        let after = g.commit("after");
        let now = Held::of(&after);
        let dataset = |quads: &Quads| rdf::Dataset::from_quads(quads.iter().cloned());
        assert!(
            dataset(&now.quads)
                .is_isomorphic(&dataset(&expected), &Default::default())
                .unwrap(),
            "{}\nexpected\n{}\ngot\n{}",
            shown(),
            lines(&expected),
            lines(&now.quads)
        );
        let copy = Snapshot::from_bytes(&after.to_bytes());
        let copy = copy.unwrap_or_else(|e| panic!("{e}\n{}", shown()));
        assert_eq!(copy.content_digest(), after.content_digest());
        if !mixed {
            let loaded = rdf::from_dataset(&dataset(&now.quads), None, "loaded").unwrap();
            let loaded_lines = lines(&Held::of(&loaded).quads);
            assert_eq!(lines(&now.quads), loaded_lines, "{}", shown());
            assert_eq!(
                after.content_digest(),
                loaded.content_digest(),
                "{}",
                shown()
            );
            continue;
        }
        assert_eq!(now.attributes, held.attributes, "{}", shown());
        assert_eq!(now.foreign, held.foreign, "{}", shown());
        let gone: BTreeSet<EdgeId> = gone.iter().map(edge_id).collect();
        let mut weights = held.weights.clone();
        weights.retain(|id, _| !gone.contains(id));
        assert_eq!(now.weights, weights, "{}", shown());
        for n in &held.lonely {
            assert!(after.has_node(n), "{n} is gone: {}", shown());
        }
        for n in now.lonely.difference(&held.lonely) {
            assert!(now.attributes.contains_key(n), "{n} is left: {}", shown());
        }
        // Blank nodes with such data, or connected to one, are the nodes they were. (A reifier that
        // is the attributes of an edge has a label in queries only, `_:r…`.)
        let mut tied = now.tied(&expected);
        tied.retain(|b| !b.starts_with("_:r"));
        for q in &expected {
            if let Term::Triple(t) = q.object()
                && q.predicate().to_string() == REIFIES
            {
                let (s, p, o) = (t.subject(), t.predicate(), t.object());
                let graph = q.graph().cloned();
                let q_annotated = Quad::new(s.clone(), p.clone(), o.clone(), graph).unwrap();
                let id = edge_id(&q_annotated);
                let edge = after.parallel_edge(&id[0], &id[1], &id[2]);
                if edge.is_ok_and(|e| !e.attrs.is_empty()) && !now.foreign.contains_key(&id) {
                    tied.remove(&q.subject().to_node_id());
                }
            }
        }
        for q in held.quads.intersection(&expected) {
            let words = q.to_nquads();
            let mut blanks = words.split(' ').filter(|w| w.starts_with("_:")).peekable();
            if blanks.peek().is_some() && blanks.all(|b| tied.contains(b)) {
                assert!(
                    now.quads.contains(q),
                    "{q:?} moved: {}\ngot\n{}",
                    shown(),
                    lines(&now.quads)
                );
            }
        }
    }
    changes
}

#[test]
fn copies_are_counted_by_the_blank_nodes_that_are_there() {
    // A copy lacks the blank node that is the attributes of a triple. Which canonical number that one
    // has depends on the structure.
    let mut hidden = BTreeSet::new();
    for shape in 0..ANNOTATED {
        let doc: String = (0..5).map(|i| annotated_document(shape, i)).collect();
        let s = parse(&doc, Format::NQuads);
        let mut g = s.branch();
        let same_as_loading = |g: &mut Graph, what: &str| {
            let after = g.commit(what);
            let dataset = rdf::to_dataset(&after).unwrap();
            let loaded = parse(&dataset.to_nquads(), Format::NQuads);
            assert_eq!(after.nodes(), loaded.nodes(), "shape {shape}: {what}");
            assert_eq!(after.content_digest(), loaded.content_digest(), "{what}");
            dataset.len()
        };
        let size = same_as_loading(&mut g, "five copies");
        let edges = s.parallel_edges().unwrap();
        let ids: String = edges
            .iter()
            .map(|e| format!("{} {} {} ", e.u, e.v, e.key))
            .collect();
        hidden.extend((0..2).filter(|n| !ids.contains(&format!("_{n} "))));

        let (graph, triples) = annotated(shape, ["?c", "?d", "?r"]);
        let all = triples.join(" . ");
        let all = match &*graph {
            "" => all,
            graph => format!("GRAPH {graph} {{ {all} }}"),
        };
        // The first copy, one in the middle, and the last one.
        for (left, at) in [(4, 0), (3, 2), (2, 2)] {
            let one = format!("{{ SELECT ?c {{ {all} }} ORDER BY ?c OFFSET {at} LIMIT 1 }}");
            for text in [
                format!("INSERT {{ ?c <urn:more> 1 }} WHERE {{ {one} }}"),
                "DELETE WHERE { ?c <urn:more> 1 }".to_string(),
                format!("DELETE {{ {all} }} WHERE {{ {one} {all} }}"),
            ] {
                let stats = sparql::update(&mut g, &text, &UpdateOptions::default()).unwrap();
                assert!(stats.deleted + stats.inserted > 0, "shape {shape}: {text}");
                same_as_loading(&mut g, &text);
            }
            assert_eq!(same_as_loading(&mut g, "one copy less"), size / 5 * left);
        }
        // One more goes to the end of those that are left.
        let (one_more, options) = (annotated_document(shape, 0), ParseOptions::default());
        rdf::append_into(&mut g, &one_more, Format::NQuads, &options).unwrap();
        assert_eq!(same_as_loading(&mut g, "one copy more"), size / 5 * 3);
    }
    assert_eq!(hidden, BTreeSet::from([0, 1]));
}

#[test]
fn new_blank_nodes_are_no_nodes_that_are_not_rdf() {
    let bnode = "WHERE { BIND(BNODE() AS ?b) }";
    // The names that a new blank node has until it gets its label, as IDs of nodes that are no terms.
    let in_term = |label: &str| format!("<<( {label} <urn:p> <urn:o> )>>");
    for name in ["_:new 1", "_:new 2", "_:sparql 1", "_:reifier 0"] {
        let (inner, outer) = (in_term(name), in_term("<urn:s>"));
        let outer = outer.replace("<urn:o>", &inner);
        let mut base = Graph::new_multi(true);
        base.add_nodes(["urn:o", "urn:s", name, &inner, &outer])
            .unwrap();
        for (s, o) in [(name, "urn:o"), ("urn:s", &inner), ("urn:s", &outer)] {
            base.add_parallel_edge(s, o, Some("urn:p"), 1, tags())
                .unwrap();
        }
        base.add_parallel_edge(name, &inner, Some(REIFIES), 1, tags())
            .unwrap();
        let key = format!("urn:p {name}");
        base.add_parallel_edge("urn:s", "urn:o", Some(&key), 1, tags())
            .unwrap();
        let base = base.commit("not RDF");
        let held = base.parallel_edges().unwrap();
        for quad in [
            "_ <urn:p> <urn:o>".to_string(),
            "<urn:s> <urn:p> <<( _ <urn:p> <urn:o> )>>".to_string(),
            format!("<urn:s> <urn:p> {}", outer.replace(name, "_")),
            format!("_ {REIFIES} <<( _ <urn:p> <urn:o> )>>"),
            "GRAPH _ { <urn:s> <urn:p> <urn:o> }".to_string(),
        ] {
            let with = |blank: &str| quad.replace("_ ", &format!("{blank} "));
            let nquads = match quad.strip_prefix("GRAPH _ { ") {
                Some(triple) => triple.replace('}', "_:1 ."),
                None => with("_:1") + " .",
            };
            let expected = parse(&nquads, Format::NQuads).parallel_edges().unwrap();
            for text in [
                None,
                Some(format!("INSERT DATA {{ {} }}", with("_:x"))),
                Some(format!("INSERT {{ {} }} {bnode}", with("?b"))),
                Some(format!(
                    "DELETE {{ {0} }} INSERT {{ {0} }} {bnode}",
                    with("?b")
                )),
            ] {
                // (The grammar has no blank node there.)
                if text.as_ref().is_some_and(|t| t.contains("GRAPH _:x")) {
                    continue;
                }
                let mut g = base.branch();
                let shown = format!("{name}: {quad} {text:?}");
                match text {
                    None => {
                        let options = ParseOptions::default();
                        rdf::append_into(&mut g, &nquads, Format::NQuads, &options).unwrap();
                    }
                    Some(text) => {
                        let stats = sparql::update(&mut g, &text, &UpdateOptions::default());
                        let stats = stats.unwrap_or_else(|e| panic!("{e}: {shown}"));
                        assert_eq!((stats.deleted, stats.inserted), (0, 1), "{shown}");
                    }
                }
                let mut all = g.commit("").parallel_edges().unwrap();
                for e in &held {
                    let i = all.iter().position(|other| other == e);
                    all.remove(i.unwrap_or_else(|| panic!("{e:?} is gone: {shown}")));
                }
                assert_eq!(all, expected, "{shown}");
            }
            // Nothing has a new blank node, so there is nothing to delete.
            let mut g = base.branch();
            let text = format!("DELETE {{ {} }} {bnode}", with("?b"));
            let stats = sparql::update(&mut g, &text, &UpdateOptions::default()).unwrap();
            assert_eq!((stats.deleted, g.has_uncommitted_edits()), (0, false));
        }
    }
}

#[test]
fn holes_in_the_numbers_of_copies_are_closed() {
    const COPIES: usize = 5;
    // A merge keeps the numbers that its sides have given.
    let one = "_:b <urn:p> <urn:o> .";
    let more = "[] <urn:p> <urn:o> . ".repeat(2);
    let base = parse(&more, Format::Turtle);
    let side = |doc: &str| {
        let mut g = base.branch();
        rdf::load_into(&mut g, doc, Format::Turtle, &ParseOptions::default()).unwrap();
        g.commit("side")
    };
    let three = side(&"[] <urn:p> <urn:o> . ".repeat(3));
    let merged = merge_with(&side(""), &three, "merged", None, Nodes::Implied).unwrap();
    let numbers = |s: &Snapshot| -> BTreeSet<usize> {
        let nodes = s.nodes();
        let labels = nodes.iter().filter_map(|n| n.strip_prefix("_:b"));
        let number = |label: &str| match label.split('_').next().unwrap().split_once('x') {
            Some((_, copy)) => copy.parse().unwrap(),
            None => 0,
        };
        labels.map(number).collect()
    };
    assert_eq!(numbers(&merged), BTreeSet::from([2]));
    let insert = format!("INSERT DATA {{ {one} }}");
    let append = |g: &mut Graph, doc: &str| {
        rdf::append_into(g, doc, Format::NTriples, &ParseOptions::default()).unwrap();
    };
    let update = |g: &mut Graph, text: &str| {
        let stats = sparql::update(g, text, &UpdateOptions::default()).unwrap();
        assert!(stats.deleted + stats.inserted > 0, "{text}");
    };
    for by_update in [false, true] {
        let mut g = merged.branch();
        if by_update {
            update(&mut g, &insert);
        } else {
            append(&mut g, one);
        }
        let s = g.commit("one more");
        assert_eq!(s.content_digest(), base.content_digest());
    }

    // Any copies can be there, of one blank node or of two, and one of them may have to stay.
    for (doc, ends) in [
        (one, &[""][..]),
        ("_:b <urn:p> _:c . _:c <urn:q> \"1\" .", &["_0", "_1"]),
    ] {
        let doc = doc.replace(" . ", " .\n");
        let copies = |n: usize| -> String {
            let copy = |i| doc.replace("_:b", &format!("_:b{i}")) + "\n";
            (0..n)
                .map(|i| copy(i).replace("_:c", &format!("_:c{i}")))
                .collect()
        };
        let all = parse(&copies(COPIES), Format::NTriples);
        let first = all
            .nodes()
            .iter()
            .find(|n| n.starts_with("_:"))
            .unwrap()
            .to_string();
        let key = first.split('_').nth(1).unwrap()[1..].to_string();
        let id = |copy: usize, end: &str| match copy {
            0 => format!("_:{key}{end}"),
            n => format!("_:{key}x{n}{end}"),
        };
        for there in 1..1usize << COPIES {
            let there: Vec<usize> = (0..COPIES).filter(|n| there >> n & 1 == 1).collect();
            let mut g = all.branch();
            for n in (0..COPIES).filter(|n| !there.contains(n)) {
                for end in ends {
                    g.remove_node(&id(n, end)).unwrap();
                }
            }
            let holes = g.commit("holes");
            for stays in there.iter().copied().map(Some).chain([None]) {
                for deleted in there.iter().copied().map(Some).chain([None]) {
                    if deleted.is_some() && deleted == stays {
                        continue;
                    }
                    let mut g = holes.branch();
                    if let Some(n) = stays {
                        g.set_node_attr(&id(n, ends[0]), "v", 1).unwrap();
                    }
                    let left = match deleted {
                        Some(n) => {
                            let i = there.iter().position(|t| *t == n).unwrap();
                            let query = format!(
                                "DELETE {{ ?b ?p ?o . ?o ?q ?r }} WHERE {{
                                     {{ SELECT ?b {{ ?b <urn:p> ?x }} ORDER BY ?b OFFSET {i} LIMIT 1 }}
                                     ?b ?p ?o OPTIONAL {{ ?o ?q ?r }} }}"
                            );
                            update(&mut g, &query);
                            there.len() - 1
                        }
                        None => {
                            append(&mut g, &doc);
                            there.len() + 1
                        }
                    };
                    let s = g.commit("closed");
                    let shown = format!("{there:?}, {deleted:?} deleted, {stays:?} stays");
                    if stays.is_none() {
                        let loaded = parse(&copies(left), Format::NTriples);
                        assert_eq!(s.content_digest(), loaded.content_digest(), "{shown}");
                    }
                    let others = (0..).filter(|n| Some(*n) != stays);
                    let others = others.take(left - usize::from(stays.is_some()));
                    assert_eq!(numbers(&s), others.chain(stays).collect(), "{shown}");
                }
            }
        }
    }
}

#[test]
fn update_parameters_equal_written_terms() {
    let options = UpdateOptions {
        bindings: vec![
            ("?graph".into(), Term::iri("urn:g").unwrap()),
            ("predicate".into(), Term::iri("urn:p").unwrap()),
            ("unused".into(), Term::blank("unused").unwrap()),
        ],
        ..Default::default()
    };
    for seed in 1..=100 {
        let mut rng = Rng(seed);
        let before = parse(&random_document(&mut rng), Format::NQuads);
        let held = Held::of(&before);
        let (text, _) = random_update(&mut rng, &before, &held.quads);
        // A SELECT has its own scope; replace only terms outside it.
        let (outer, rest) = text.split_at(text.find("SELECT").unwrap_or(text.len()));
        let bound = outer
            .replace("<urn:g>", "?graph")
            .replace("<urn:p>", "$predicate")
            + rest;
        let mut expected = before.branch();
        let mut actual = before.branch();
        let stats = sparql::update(&mut expected, &text, &UpdateOptions::default()).unwrap();
        assert_eq!(
            sparql::update(&mut actual, &bound, &options).unwrap(),
            stats,
            "{bound}"
        );
        assert_eq!(
            actual.commit("").content_digest(),
            expected.commit("").content_digest(),
            "{bound}"
        );
    }
}

#[test]
fn a_parameter_does_not_follow_a_reused_blank_node_label() {
    let before = parse("_:a <urn:p> 1 . _:b <urn:p> 1 .", Format::Turtle);
    let expected = parse("_:a <urn:p> 1 . _:b <urn:q> 2 .", Format::Turtle);
    for q in rdf::to_dataset(&before).unwrap().quads() {
        let mut g = before.branch();
        let options = UpdateOptions {
            bindings: vec![("b".into(), q.subject().clone())],
            ..Default::default()
        };
        let text = "DELETE DATA { ?b <urn:p> 1 }; INSERT DATA { ?b <urn:q> 2 }";
        sparql::update(&mut g, text, &options).unwrap();
        assert_eq!(g.commit("").content_digest(), expected.content_digest());
    }
}

/// The labels are those that new blank nodes get, so another snapshot has them as well.
#[test]
fn a_parameter_that_the_workspace_does_not_have_names_no_new_blank_node() {
    let label = |text: &str| {
        let quads = rdf::to_dataset(&parse(text, Format::Turtle)).unwrap();
        quads.quads()[0].subject().clone()
    };
    let b = label("[] <urn:p> 1 .");
    let inner = Term::from_node_id(&format!("<<( {} <urn:p> <urn:o> )>>", b.to_node_id())).unwrap();
    let options = UpdateOptions {
        bindings: vec![("b".into(), b.clone()), ("t".into(), inner)],
        load: Some(sparql::Loader::new(|_| {
            rdf::parse_dataset("[] <urn:p> 1 .", Format::Turtle, None).map(Document::Dataset)
        })),
        ..Default::default()
    };
    let new = "INSERT DATA { [] <urn:p> 1 }";
    for (text, expected) in [
        (
            format!("{new}; DELETE DATA {{ ?b <urn:p> 1 }}"),
            "_:n <urn:p> 1 .",
        ),
        (
            format!("{new}; DELETE WHERE {{ ?b <urn:p> ?o }}"),
            "_:n <urn:p> 1 .",
        ),
        (
            "LOAD <urn:d>; DELETE DATA { ?b <urn:p> 1 }".into(),
            "_:n <urn:p> 1 .",
        ),
        (
            format!("{new}; INSERT DATA {{ ?b <urn:q> 2 }}"),
            "_:n <urn:p> 1 . _:b <urn:q> 2 .",
        ),
        (
            "INSERT DATA { [] <urn:p> 1 . ?b <urn:q> 2 }".into(),
            "_:n <urn:p> 1 . _:b <urn:q> 2 .",
        ),
        (
            format!("INSERT DATA {{ ?b <urn:q> 2 }}; {new}"),
            "_:n <urn:p> 1 . _:b <urn:q> 2 .",
        ),
        // Once it is there, it is one node for all operations that follow.
        (
            format!("INSERT DATA {{ ?b <urn:q> 2 }}; {new}; INSERT DATA {{ ?b <urn:q> 3 }}"),
            "_:n <urn:p> 1 . _:b <urn:q> 2, 3 .",
        ),
        (
            format!("{new}; INSERT {{ ?b <urn:q> ?x }} WHERE {{ ?x <urn:p> 1 }}"),
            "_:n <urn:p> 1 . _:b <urn:q> _:n .",
        ),
        (
            format!("{new}; INSERT DATA {{ <urn:s> <urn:q> ?t }}; INSERT DATA {{ ?b <urn:q> 2 }}"),
            "_:n <urn:p> 1 . <urn:s> <urn:q> <<( _:b <urn:p> <urn:o> )>> . _:b <urn:q> 2 .",
        ),
    ] {
        let mut g = parse("", Format::Turtle).branch();
        sparql::update(&mut g, &text, &options).unwrap();
        let expected = parse(expected, Format::Turtle);
        assert_eq!(
            g.commit("").content_digest(),
            expected.content_digest(),
            "{text}"
        );
    }
    // The label of a blank node that is only inside a triple term, or that attributes stand for, is taken.
    for (before, blank, after) in [
        (
            "<urn:s> <urn:q> <<( _:x <urn:p> <urn:o> )>> .",
            "SELECT ?b { ?s <urn:q> ?t BIND(SUBJECT(?t) AS ?b) }",
            "<urn:s> <urn:q> <<( _:x <urn:p> <urn:o> )>> . _:x <urn:r> 2 .",
        ),
        (
            "<urn:a> <urn:p> <urn:b> {| <urn:q> 1 |} .",
            "SELECT ?b { ?b <urn:q> 1 }",
            "<urn:a> <urn:p> <urn:b> {| <urn:q> 1 ; <urn:r> 2 |} .",
        ),
    ] {
        let before = parse(before, Format::Turtle);
        let blank = Term::from_node_id(&select(&before, blank)[0][0]).unwrap();
        let options = UpdateOptions {
            bindings: vec![("b".into(), blank)],
            ..Default::default()
        };
        let mut g = before.branch();
        sparql::update(&mut g, "INSERT DATA { ?b <urn:r> 2 }", &options).unwrap();
        let after = parse(after, Format::Turtle);
        assert_eq!(g.commit("").content_digest(), after.content_digest());
    }
}

#[test]
fn update_parameters_do_not_enter_select_subqueries() {
    let mut g = Graph::new_multi(true);
    let options = UpdateOptions {
        bindings: vec![("g".into(), Term::from_node_id("\"outer\"").unwrap())],
        ..Default::default()
    };
    let request = "INSERT DATA { GRAPH <urn:inner> { <urn:a> <urn:p> 1 } };
                   INSERT { ?s <urn:q> ?g }
                   WHERE { SELECT ?s WHERE { GRAPH ?g { ?s <urn:p> 1 } } }";
    for operation in ["INSERT", "DELETE"] {
        let bad = format!("{request}; {operation} DATA {{ ?missing <urn:p> ?g }}");
        assert!(matches!(
            sparql::update(&mut g, &bad, &options),
            Err(Error::QuerySyntax { position, .. }) if position == bad.find("?missing").unwrap()
        ));
        assert!(!g.has_uncommitted_edits());
    }
    sparql::update(&mut g, request, &options).unwrap();
    assert_eq!(
        select(&g.commit(""), "SELECT ?x { <urn:a> <urn:q> ?x }"),
        [["\"outer\""]]
    );
}

#[test]
fn update_graph_parameters_must_be_iris() {
    let mut g = Graph::new_multi(true);
    let options = UpdateOptions {
        bindings: vec![("g".into(), Term::blank("b").unwrap())],
        ..Default::default()
    };
    for text in [
        "CLEAR SILENT GRAPH ?g",
        "WITH ?g DELETE {} WHERE {}",
        "INSERT {} USING NAMED ?g WHERE {}",
        "INSERT DATA { GRAPH ?g {} }",
        "INSERT { GRAPH ?g {} } WHERE {}",
        "DELETE {} WHERE { GRAPH ?g {} }",
    ] {
        let error = sparql::update(&mut g, text, &options).unwrap_err();
        assert!(
            matches!(error, Error::QuerySyntax { position, .. } if position == text.find("?g").unwrap()),
            "{text}: {error}"
        );
    }
}

#[test]
fn random_updates_equal_loading_the_resulting_dataset() {
    let changes: usize = (0..150)
        .map(|seed| check_random_updates(seed, 8, false))
        .sum();
    assert!(changes > 500, "{changes}");
}

#[test]
fn random_updates_leave_alone_what_rdf_does_not_see() {
    let changes: usize = (0..150)
        .map(|seed| check_random_updates(seed, 9, true))
        .sum();
    assert!(changes > 500, "{changes}");
}

#[test]
fn a_failing_update_changes_nothing() {
    let base = parse(DOC, Format::Turtle);
    let mut g = base.branch();
    sparql::update(
        &mut g,
        "INSERT DATA { <http://example.org/x> <http://example.org/p> 1 }",
        &UpdateOptions::default(),
    )
    .unwrap();
    let before = nquads(&g.commit("before"));
    let dirty = g.has_uncommitted_edits();
    let e = sparql::update(
        &mut g,
        "INSERT DATA { <http://example.org/y> <http://example.org/p> 2 } ; CLEAR GRAPH <http://example.org/none>",
        &UpdateOptions::default(),
    );
    assert!(e.is_err());
    assert_eq!(g.has_uncommitted_edits(), dirty);
    assert_eq!(nquads(&g.commit("after")), before);
    // The SILENT form succeeds.
    sparql::update(
        &mut g,
        "CLEAR SILENT GRAPH <http://example.org/none>",
        &UpdateOptions::default(),
    )
    .unwrap();
    // An attribute that no annotation can stand for stays beside an update that does not concern it,
    // and whatever reads annotations is refused.
    let (flu, virus) = ("http://example.org/flu", "http://example.org/virus");
    let caused_by = "http://example.org/causedBy";
    let attrs = [(rdf::RDF_REIFIES, Value::from("note"))];
    let mut g = base.branch();
    g.set_parallel_edge(flu, virus, caused_by, 1, attrs.clone())
        .unwrap();
    let options = UpdateOptions::default();
    let insert = "INSERT DATA { [] <http://example.org/p> 2 }";
    assert_eq!(
        sparql::update(&mut g, insert, &options).unwrap().inserted,
        1
    );
    let after = g.commit("after");
    let kept = after.parallel_edge(flu, virus, caused_by).unwrap();
    assert!(
        kept.attrs
            .iter()
            .map(|(k, v)| (&**k, v))
            .eq(attrs.iter().map(|(k, v)| (*k, v)))
    );
    let read = format!("{insert} ; DELETE WHERE {{ ?s ?p ?o }}");
    let e = sparql::update(&mut g, &read, &options);
    assert!(e.unwrap_err().to_string().contains("is reserved"));
    assert_eq!(g.commit("").content_digest(), after.content_digest());
    let e = sparql::query(&after, "SELECT * { ?s ?p ?o }", &QueryOptions::default());
    assert!(e.unwrap_err().to_string().contains("is reserved"));
}

#[test]
fn operations_of_a_request_see_each_other() {
    let mut g = parse(DOC, Format::Turtle).branch();
    let stats = sparql::update(
        &mut g,
        "PREFIX : <http://example.org/>
         INSERT DATA { :x :p :y } ;
         INSERT { ?b :q ?a } WHERE { ?a :p ?b } ;
         DELETE WHERE { :x :p ?o }",
        &UpdateOptions::default(),
    )
    .unwrap();
    assert_eq!(stats.operations, 3);
    let s = g.commit("x");
    assert_eq!(
        select(
            &s,
            "SELECT ?s { ?s <http://example.org/q> <http://example.org/x> }"
        ),
        [["<http://example.org/y>"]]
    );
    assert!(
        select(
            &s,
            "SELECT * { <http://example.org/x> <http://example.org/p> ?o }"
        )
        .is_empty()
    );
}

/// Solutions as variable → number of the node.
type Solutions = Vec<std::collections::BTreeMap<char, u64>>;

#[test]
fn minus_follows_its_definition() {
    // SPARQL 1.1, section 18.5, on every pair of solutions.
    let compatible = |l: &Solutions, r: &Solutions, i: usize, j: usize| {
        let mut shared = l[i].iter().filter_map(|(v, x)| r[j].get(v).map(|y| x == y));
        shared.all(|same| same)
    };
    let optional = |l: &Solutions, r: &Solutions| -> Solutions {
        let mut out = Solutions::new();
        for (i, a) in l.iter().enumerate() {
            let matches: Vec<usize> = (0..r.len()).filter(|&j| compatible(l, r, i, j)).collect();
            if matches.is_empty() {
                out.push(a.clone());
            }
            for j in matches {
                out.push(a.iter().chain(&r[j]).map(|(v, x)| (*v, *x)).collect());
            }
        }
        out
    };
    let minus = |l: &Solutions, r: &Solutions| -> Solutions {
        let disjoint = |i: usize, j: usize| !l[i].keys().any(|v| r[j].contains_key(v));
        let kept = |i: &usize| (0..r.len()).all(|j| !compatible(l, r, *i, j) || disjoint(*i, j));
        (0..l.len()).filter(kept).map(|i| l[i].clone()).collect()
    };
    let mut state = 345u64;
    let mut below = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    let mut removed = 0;
    for _ in 0..150 {
        // Four relations between five nodes.
        let edges: Vec<BTreeSet<(u64, u64)>> = (0..4)
            .map(|_| (0..below(9)).map(|_| (below(5), below(5))).collect())
            .collect();
        let doc: String = edges
            .iter()
            .enumerate()
            .flat_map(|(p, pairs)| {
                let line =
                    move |&(s, o): &(u64, u64)| format!("<urn:{s}> <urn:p{p}> <urn:{o}> .\n");
                pairs.iter().map(line)
            })
            .collect();
        let s = parse(&doc, Format::NTriples);
        // The right side shares variables that are bound always, sometimes, or never.
        for (left, right) in [
            (["xy", "yz"], ["xw", "xz"]),
            (["xy", "yz"], ["vw", "wz"]),
            (["xy", "yz"], ["yz", "zx"]),
            (["xy", "xz"], ["xz", "zy"]),
            (["xy", "yz"], ["uv", "vw"]),
        ] {
            let pattern = |k: usize, vars: &str| {
                let v: Vec<char> = vars.chars().collect();
                format!("?{} <urn:p{k}> ?{}", v[0], v[1])
            };
            let query = format!(
                "SELECT * {{ {} OPTIONAL {{ {} }} MINUS {{ {} OPTIONAL {{ {} }} }} }}",
                pattern(0, left[0]),
                pattern(1, left[1]),
                pattern(2, right[0]),
                pattern(3, right[1]),
            );
            let matches = |k: usize, vars: &str| -> Solutions {
                let v: Vec<char> = vars.chars().collect();
                let pairs = edges[k].iter().filter(|(a, b)| v[0] != v[1] || a == b);
                pairs.map(|&(a, b)| [(v[0], a), (v[1], b)].into()).collect()
            };
            let l = optional(&matches(0, left[0]), &matches(1, left[1]));
            let r = optional(&matches(2, right[0]), &matches(3, right[1]));
            let mut expected = minus(&l, &r);
            removed += l.len() - expected.len();
            let result = sparql::query(&s, &query, &QueryOptions::default()).unwrap();
            let result = result.solutions().unwrap();
            let mut got: Solutions = (0..result.rows().len())
                .map(|i| {
                    let value = |v: char| result.get(i, &v.to_string()).map(Term::to_node_id);
                    let bound = "xyz".chars().filter_map(|v| value(v).map(|id| (v, id)));
                    bound.map(|(v, id)| (v, id[4..].parse().unwrap())).collect()
                })
                .collect();
            expected.sort();
            got.sort();
            assert_eq!(got, expected, "{query}\n{doc}");
        }
    }
    assert!(removed > 500, "{removed}");
}

/// Whether `run` takes time about linear in the size it is given: eight times the size takes as long
/// as eight runs, or 8 times as long if every item is compared with all before it. Other processes
/// can only slow a run down, so the fastest of up to eight attempts counts, and they slow down the
/// eight runs as much as the one.
fn grows_linearly(n: usize, run: &dyn Fn(usize) -> Duration) -> bool {
    let (mut small, mut large) = (Duration::MAX, Duration::MAX);
    (0..8).any(|_| {
        small = small.min((0..8).map(|_| run(n)).sum());
        large = large.min(run(8 * n));
        large * 2 < small * 5
    })
}

#[test]
fn work_is_linear_in_the_items_of_a_request() {
    const N: usize = 4_000;
    // Distinct pairs, some with a second predicate, and some statements twice.
    let empty = parse("", Format::NTriples);
    let insert = |n: usize| {
        let mut doc = String::new();
        for i in 0..n {
            let pair = |p: &str| format!("<urn:s{i}> <urn:{p}> <urn:o{i}> .\n");
            doc += &pair("p");
            if i % 5 == 0 {
                doc += &pair("q");
            }
            if i % 7 == 0 {
                doc += &pair("p");
            }
        }
        let request = Update::parse(&format!("INSERT DATA {{ {doc} }}"), None).unwrap();
        let mut g = empty.branch();
        let start = Instant::now();
        let stats = request.run(&mut g, &UpdateOptions::default()).unwrap();
        let elapsed = start.elapsed();
        assert_eq!((stats.deleted, stats.inserted), (0, n + n.div_ceil(5)));
        let expected = parse(&doc, Format::NTriples).content_digest();
        assert_eq!(g.commit("inserted").content_digest(), expected);
        elapsed
    };
    // A star: a hub with a loop and n - 1 leaves, of which every third has a property.
    let star = |n: usize| {
        let mut doc = "<urn:hub> <urn:p> <urn:hub> .\n".to_string();
        for i in 1..n {
            doc += &format!("<urn:hub> <urn:p> <urn:n{i}> .\n");
            if i % 3 == 0 {
                doc += &format!("<urn:n{i}> <urn:q> <urn:marked> .\n");
            }
        }
        parse(&doc, Format::NTriples)
    };
    let stars = [star(N), star(8 * N)];
    let of_size = |n: usize| &stars[usize::from(n > N)];
    // The hub and the leaves that `keep` admits, once each.
    let ends = |query: &'static str, keep: fn(usize) -> bool| {
        move |n: usize| {
            let start = Instant::now();
            let rows = select(of_size(n), query);
            let elapsed = start.elapsed();
            let leaves = (1..n).filter(|&i| keep(i)).map(|i| format!("<urn:n{i}>"));
            let expected: BTreeSet<String> = leaves.chain(["<urn:hub>".into()]).collect();
            assert_eq!(rows.len(), expected.len(), "{query}");
            assert_eq!(
                rows.into_iter().flatten().collect::<BTreeSet<_>>(),
                expected
            );
            elapsed
        }
    };
    let forward = ends("SELECT ?x { <urn:hub> <urn:p>? ?x }", |_| true);
    let backward = ends("SELECT ?x { ?x (^<urn:p>)? <urn:hub> }", |_| true);
    let minus = ends(
        "SELECT ?x { <urn:hub> <urn:p> ?x MINUS { ?x <urn:q> ?y } }",
        |i| i % 3 != 0,
    );
    let describe = |n: usize| {
        let (s, query) = (of_size(n), "DESCRIBE ?x { <urn:hub> <urn:p> ?x }");
        let start = Instant::now();
        let r = sparql::query(s, query, &QueryOptions::default()).unwrap();
        let elapsed = start.elapsed();
        assert_eq!(r.to_dataset().unwrap(), rdf::to_dataset(s).unwrap());
        elapsed
    };
    let operations: [(&str, &dyn Fn(usize) -> Duration); 5] = [
        ("INSERT DATA", &insert),
        ("a path with ?", &forward),
        ("a reversed path with ?", &backward),
        ("MINUS", &minus),
        ("DESCRIBE", &describe),
    ];
    let quadratic: Vec<&str> = operations
        .iter()
        .filter(|(_, run)| !grows_linearly(N, *run))
        .map(|(name, _)| *name)
        .collect();
    assert!(quadratic.is_empty(), "{quadratic:?}");
}

#[test]
fn stats_count_the_net_effect_of_each_operation() {
    // Ground quads are changed in place; blank nodes and annotations take the other path.
    for object in [":o", "[]", ":o {| :since 1 |}", "[ :q :r ] {| :since 1 |}"] {
        let doc = format!(
            "PREFIX : <http://example.org/> :s :p {object} . :g1 {{ :s :p {object} . :s :q 1, 2 }}
             :g2 {{ :s :q 2, 3 }}"
        );
        let s = parse(&doc, Format::TriG);
        let update = |text: &str| {
            let mut g = s.branch();
            let text = format!("PREFIX : <http://example.org/> {text}");
            let stats = sparql::update(&mut g, &text, &UpdateOptions::default()).unwrap();
            let changed = g.has_uncommitted_edits();
            (
                (stats.deleted, stats.inserted),
                changed,
                nquads(&g.commit("")),
            )
        };
        let same = "DELETE { :s :p ?x } INSERT { :s :p ?x } WHERE { :s :p ?x }";
        assert_eq!(update(same), ((0, 0), false, nquads(&s)), "{object}");
        let graphs = "DELETE { GRAPH ?g { ?s ?p ?o } } INSERT { GRAPH ?g { ?s ?p ?o } } WHERE { GRAPH ?g { ?s ?p ?o } }";
        assert_eq!(update(graphs), ((0, 0), false, nquads(&s)), "{object}");
        // One more quad, inserted twice, and one that was not there to delete.
        let more =
            "DELETE { :s :p ?x . :s :none ?x } INSERT { :s :p ?x . :s :new 1 } WHERE { :s :p ?x }";
        let (stats, changed, _) = update(more);
        assert_eq!((stats, changed), ((0, 1), true), "{object}");
        // Operations are summed, even when one undoes the other.
        let undone =
            "INSERT DATA { :s :new [] } ; DELETE { ?s ?p ?o } WHERE { ?s :new ?o ; ?p ?o }";
        assert_eq!(update(undone).0, (1, 1), "{object}");
        // Graphs that overlap, against the operations on sets of quads.
        let before = nquads(&s);
        for kind in ["ADD", "COPY", "MOVE"] {
            for (from, to) in [
                ("g1", "g2"),
                ("g2", "g1"),
                ("g1", ""),
                ("", "g1"),
                ("g1", "g1"),
            ] {
                let end = |graph: &str| match graph {
                    "" => " .\n".to_string(),
                    g => format!(" <{EX}{g}> .\n"),
                };
                let of = |graph: &str| -> Vec<&String> {
                    let in_graph = |q: &&String| match graph {
                        "" => !["g1", "g2"].iter().any(|g| q.ends_with(&end(g))),
                        g => q.ends_with(&end(g)),
                    };
                    before.iter().filter(in_graph).collect()
                };
                let mut after = before.clone();
                if from != to {
                    let doomed = [("COPY", vec![to]), ("MOVE", vec![to, from])];
                    let doomed = doomed
                        .iter()
                        .filter(|(k, _)| *k == kind)
                        .flat_map(|(_, g)| g);
                    for quad in doomed.flat_map(|g| of(g)) {
                        after.remove(quad);
                    }
                    let source = of(from).into_iter();
                    after.extend(
                        source.map(|q| q.strip_suffix(&end(from)).unwrap().to_string() + &end(to)),
                    );
                }
                let expected = (
                    before.difference(&after).count(),
                    after.difference(&before).count(),
                );
                let name = |g: &str| {
                    if g.is_empty() {
                        "DEFAULT".into()
                    } else {
                        format!(":{g}")
                    }
                };
                let text = format!("{kind} {} TO {}", name(from), name(to));
                assert_eq!(update(&text).0, expected, "{text} with {object}");
            }
        }
    }
}

#[test]
fn a_request_has_one_sequence_of_random_values() {
    let mint = |function: &str| {
        format!("INSERT {{ <urn:a> <urn:p> ?id }} WHERE {{ BIND({function} AS ?id) }}")
    };
    let run = |text: &str, seed: u64| {
        let mut g = Graph::new_multi(true);
        let options = UpdateOptions {
            seed,
            ..Default::default()
        };
        let inserted = sparql::update(&mut g, text, &options).unwrap().inserted;
        (inserted, nquads(&g.commit("")))
    };
    // The seed 0x9E3779B97F4A7C15 gives the state from which the generator does not move.
    for seed in [0, 7, u64::MAX, 0x9E37_79B9_7F4A_7C15] {
        for functions in [
            ["UUID()", "UUID()", "UUID()"],
            ["STRUUID()", "STRUUID()", "STRUUID()"],
            ["RAND()", "RAND()", "RAND()"],
            ["STRUUID()", "STRAFTER(STR(UUID()), 'uuid:')", "STRUUID()"],
        ] {
            let text = functions.map(mint).join(" ; ");
            let (inserted, quads) = run(&text, seed);
            assert_eq!((inserted, quads.len()), (3, 3), "{text} with seed {seed}");
            assert_eq!(run(&text, seed).1, quads, "{text} is reproducible");
            assert_ne!(run(&text, seed ^ 1).1, quads, "{text} depends on the seed");
        }
        // Operations continue the sequence of one query.
        let values = "SELECT (STRUUID() AS ?id) { VALUES ?x { 1 2 3 } }";
        let options = QueryOptions {
            seed,
            ..Default::default()
        };
        let r = sparql::query(&parse("", Format::Turtle), values, &options).unwrap();
        let once: BTreeSet<_> = r
            .solutions()
            .unwrap()
            .rows()
            .iter()
            .map(|row| format!("<urn:a> <urn:p> {} .\n", row[0].as_ref().unwrap()))
            .collect();
        assert_eq!(
            run(&[(); 3].map(|()| mint("STRUUID()")).join(" ; "), seed).1,
            once
        );
    }
}

#[test]
fn an_operation_resolves_iris_against_its_own_base() {
    let operation = |prologue: &str, function: &str| {
        format!(
            "{prologue} INSERT {{ <s> <relative> <ref> ; <computed> ?x }} WHERE {{ BIND({function}('ref') AS ?x) }}"
        )
    };
    let requests = [
        operation("BASE <http://a.example/x/>", "IRI"),
        operation("BASE <http://b.example/y/z>", "URI"),
        // A relative BASE, resolved against the one before it, and an inherited one.
        operation("BASE <deeper/> PREFIX : <urn:>", "IRI"),
        operation("", "URI"),
        "CLEAR SILENT GRAPH <g>".into(),
        operation("BASE <http://c.example/>", "IRI"),
    ];
    for base in [None, Some("http://option.example/".to_string())] {
        let options = UpdateOptions {
            base: base.clone(),
            ..Default::default()
        };
        let mut text = requests.join(" ;\n");
        let mut subjects = vec![
            "a.example/x/s",
            "b.example/y/s",
            "b.example/y/deeper/s",
            "c.example/s",
        ];
        if base.is_some() {
            text = format!("{} ;\n{text}", operation("", "IRI"));
            subjects.push("option.example/s");
        }
        let mut g = Graph::new_multi(true);
        sparql::update(&mut g, &text, &options).unwrap();
        let s = g.commit("");
        // Each token <ref> and each IRI("ref") name one IRI.
        let q = "SELECT ?s { ?s ?p ?o . ?s ?q ?o FILTER(STRENDS(STR(?p), '/relative') && STRENDS(STR(?q), '/computed')) }";
        let mut expected: Vec<_> = subjects.iter().map(|s| [format!("<http://{s}>")]).collect();
        expected.sort();
        let mut found = select(&s, q);
        found.sort();
        assert_eq!(found, expected, "{text}");
        assert_eq!(nquads(&s).len(), 2 * subjects.len());
    }
    // The prologue after the last operation has no effect, and without a base there is no IRI.
    let mut g = Graph::new_multi(true);
    let text =
        "INSERT { <urn:s> <urn:p> ?x } WHERE { BIND(IRI('ref') AS ?x) } ; BASE <http://a.example/>";
    let stats = sparql::update(&mut g, text, &UpdateOptions::default()).unwrap();
    assert_eq!(stats.inserted, 0);
}

#[test]
fn quads_round_trip_through_construct() {
    let s = parse(DOC, Format::Turtle);
    let r = sparql::query(
        &s,
        "CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }",
        &QueryOptions::default(),
    )
    .unwrap();
    let rebuilt = r.to_snapshot("rebuilt").unwrap();
    assert_eq!(rebuilt.content_digest(), s.content_digest());
    let quads: Vec<Quad> = r.to_dataset().unwrap().into_quads();
    assert_eq!(quads.len(), rdf::to_dataset(&s).unwrap().len());
}

/// Two graphs besides the default one, and predicates of different sizes.
fn people() -> Snapshot {
    let doc = r#"PREFIX : <http://example.org/>
:a a :P ; :knows :b , :c ; :age 30 .
:b a :P ; :knows :c ; :age 20 ; :name "Bo" .
:c :name "Cy" .
:g { :a :likes :b . :c :likes :a }
:h { :b :likes :c }"#;
    parse(doc, Format::TriG)
}

fn plan(s: &Snapshot, text: &str, run: bool) -> QueryPlan {
    let text = format!("PREFIX : <{EX}> {text}");
    sparql::explain(s, &text, &QueryOptions::default(), run)
        .unwrap_or_else(|e| panic!("{text}: {e}"))
}

#[test]
fn plans_say_how_triples_are_found() {
    let s = people();
    for (text, access, first) in [
        (
            "{ :a :knows ?y }",
            "subject",
            ":a :knows ?y  <- subject :a, 4 candidates",
        ),
        (
            "{ ?x :age 30 }",
            "object",
            "?x :age 30  <- object 30, 1 candidate",
        ),
        (
            "{ ?x :knows ?y }",
            "predicate",
            "?x :knows ?y  <- predicate :knows, 3 candidates",
        ),
        ("{ ?s ?p ?o }", "all triples", "?s ?p ?o  <- all triples"),
        (
            "{ :a ?p :b }",
            "ends",
            ":a ?p :b  <- subject :a and object :b",
        ),
        (
            "{ :a :knows+ ?y }",
            "path",
            ":a :knows+ ?y  <- paths from :a",
        ),
    ] {
        let found = plan(&s, &format!("SELECT * {text}"), false);
        assert_eq!(found.to_string().lines().next(), Some(first));
        assert_eq!(found.steps[0].access, Some(access), "{text}");
        assert_eq!(found.steps[0].rows, None, "{text}");
    }
    for (text, expected) in [
        (
            "SELECT ?n { ?x :age ?a OPTIONAL { ?x :name ?n } ?z :name ?n MINUS { ?z :knows ?x } }",
            "\
?x :age ?a  <- predicate :age, 2 candidates
OPTIONAL
  ?x :name ?n  <- subject ?x
?z :name ?n  <- object ?n where it is bound, or a join with all matches if the first solution has no value of ?n
MINUS on ?x ?z
  ?z :knows ?x  <- predicate :knows, 3 candidates
SELECT ?n
standing query: maintained",
        ),
        (
            "ASK { { ?x :age 30 } UNION { GRAPH ?g { ?x :likes :b } } FILTER NOT EXISTS { ?x :name ?n } }",
            "\
UNION
  branch 1
    ?x :age 30  <- object 30, 1 candidate
  branch 2
    GRAPH ?g  <- every named graph, 2 candidates
      ?x :likes :b  <- object :b, 1 candidate
FILTER (NOT EXISTS)
  NOT EXISTS
    ?x :name ?n  <- subject ?x
ASK
standing query: maintained",
        ),
        (
            "SELECT ?x (COUNT(*) AS ?n) { ?x ^:knows|:age ?y FILTER(?y != 20 || ?x = :c) } \
             GROUP BY ?x ORDER BY DESC(?n) LIMIT 2",
            "\
UNION
  branch 1
    ?y :knows ?x  <- predicate :knows, 3 candidates
  branch 2
    ?x :age ?y  <- predicate :age, 2 candidates
FILTER ((?y != 20) || (?x = :c))
GROUP BY ?x: COUNT(*)
BIND (COUNT(*) AS ?n)
ORDER BY DESC(?n)
SELECT ?x ?n
LIMIT 2
standing query: maintained",
        ),
    ] {
        assert_eq!(plan(&s, text, false).to_string(), expected, "{text}");
    }
}

/// The triples that the steps have read, those below them included.
fn triples_read(steps: &[PlanStep]) -> u64 {
    let of_step = |step: &PlanStep| match step.kind {
        "triple" | "path" => step.tried.unwrap(),
        _ => triples_read(&step.steps),
    };
    steps.iter().map(of_step).sum()
}

#[test]
fn plans_of_a_run_count_what_the_query_reads() {
    let s = people();
    for text in [
        "SELECT ?n { ?x :knows ?y . ?y :name ?n }",
        "SELECT * { ?x :age ?a OPTIONAL { ?x :name ?n } }",
        "SELECT * { VALUES ?x { :a :b :c } ?x :knows ?y . ?x :age ?a }",
        "SELECT * { ?x (:knows|:likes)* ?y . ?y :name ?n }",
        "SELECT * { ?x :age ?a FILTER EXISTS { ?x :knows ?y . ?y :name ?n } }",
        "SELECT * { GRAPH ?g { ?x :likes ?y } MINUS { ?x :knows ?y } }",
        "SELECT * { { SELECT ?x { ?x :knows ?y } LIMIT 1 } ?x :age ?a }",
        "SELECT * { :nobody :knows ?y . ?y :name ?n }",
        "ASK { ?x :knows ?y . ?y :name ?n }",
        "CONSTRUCT { ?y :knownBy ?x } { ?x :knows ?y }",
    ] {
        let full = format!("PREFIX : <{EX}> {text}");
        let options = QueryOptions::default();
        let query = Query::parse(&full, None).unwrap();
        let (result, stats) = query.run_with_stats(&s, &options).unwrap();
        let found = plan(&s, text, true);
        assert_eq!(
            triples_read(&found.steps),
            stats.scanned_triples,
            "{text}\n{found}"
        );
        if let QueryResult::Solutions(solutions) = result {
            let rows = found.steps.last().unwrap().rows;
            assert_eq!(rows, Some(solutions.rows().len() as u64), "{text}\n{found}");
        }
    }
    let limited = QueryOptions {
        max_solutions: Some(1),
        ..QueryOptions::default()
    };
    let text = "SELECT * { ?s ?p ?o }";
    assert!(sparql::explain(&s, text, &limited, false).is_ok());
    assert!(matches!(
        sparql::explain(&s, text, &limited, true),
        Err(Error::LimitExceeded(_))
    ));
}

#[test]
fn plans_say_what_standing_queries_do() {
    let s = people();
    for text in [
        "SELECT * { ?x :knows ?y }",
        "SELECT * { ?x :knows+ ?y }",
        "SELECT * { ?x :knows ?y FILTER(RAND() < 2) }",
        "ASK { ?x :knows ?y }",
    ] {
        let found = plan(&s, text, false);
        let full = format!("PREFIX : <{EX}> {text}");
        let options = QueryOptions::default();
        let first = sparql::StandingQuery::build(&s, &full, &options).unwrap();
        assert_eq!(found.maintained, first.is_maintained(), "{text}");
        let next = first.at(&s.branch().commit("next")).unwrap();
        let reason = next.stats().reason.as_deref().map(|reason| {
            let moved = "the previous version had no incremental plan: ";
            reason.strip_prefix(moved).unwrap()
        });
        assert_eq!(found.reason.as_deref(), reason, "{text}");
    }
    let found = plan(&s, "DESCRIBE :a", false);
    let reason = "standing SPARQL queries support SELECT and ASK";
    assert_eq!(found.reason.as_deref(), Some(reason));
    let none = QueryOptions::default();
    for text in ["SELECT * { ?x", "SELECT ?x { ?x ex:p ?y }"] {
        let expected = sparql::query(&s, text, &none).unwrap_err().to_string();
        let found = sparql::explain(&s, text, &none, false).unwrap_err();
        assert_eq!(found.to_string(), expected);
    }
}

/// Every kind of term, with text that each format has to escape.
fn terms_to_write() -> Vec<Option<Term>> {
    let mut terms = vec![None];
    for id in [
        "http://ex/a?b=1&c='2'",
        "_:x",
        "\"\"",
        "\" <a>&amp; \\\"q\\\"\\t|\\n\\r\\\\ ]]> \u{1F600} \"",
        "\"\"@en-gb",
        "\"\u{5d0}\"@he--rtl",
        "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "\"-1.50\"^^<http://www.w3.org/2001/XMLSchema#decimal>",
        "\"+.5E-3\"^^<http://www.w3.org/2001/XMLSchema#double>",
        "\"1.\"^^<http://www.w3.org/2001/XMLSchema#decimal>",
        "\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>",
        "\"x\"^^<http://ex/type>",
    ] {
        terms.push(Some(Term::from_node_id(id).unwrap()));
    }
    let mut nested = Term::blank("deep").unwrap();
    let p = Term::iri("http://ex/p")
        .unwrap()
        .as_iri()
        .unwrap()
        .to_string();
    for level in 0..rdf::MAX_NESTING {
        let Term::Iri(p) = Term::iri(&p).unwrap() else {
            unreachable!()
        };
        let subject = Term::iri(&format!("http://ex/{level}")).unwrap();
        nested = Term::from(Triple::new(subject, p, nested).unwrap());
        if level == 0 || level + 1 == rdf::MAX_NESTING {
            terms.push(Some(nested.clone()));
        }
    }
    terms
}

fn read(text: &str, format: ResultsFormat) -> chronograph_core::Result<QueryResult> {
    sparql::read_results(text, format)
}

#[test]
fn written_results_are_read_back() {
    let terms = terms_to_write();
    let mut rng = common::Rng::new(842);
    for case in 0..200 {
        let width = case % 4;
        let variables: Vec<String> = (0..width).map(|i| format!("v{i}")).collect();
        let rows = (0..case % 7)
            .map(|_| {
                let term = |_| rng.pick(&terms).clone();
                (0..width).map(term).collect()
            })
            .collect();
        let result = QueryResult::Solutions(sparql::Solutions::new(variables, rows).unwrap());
        for (format, text) in [
            (ResultsFormat::Json, result.to_json().unwrap()),
            (ResultsFormat::Xml, result.to_xml().unwrap()),
            (ResultsFormat::Tsv, result.to_tsv().unwrap()),
        ] {
            assert_eq!(read(&text, format).unwrap(), result, "{text}");
            let marked = format!("\u{FEFF}{text}");
            assert_eq!(read(&marked, format).unwrap(), result, "{marked}");
        }
        let lines = result.to_tsv().unwrap().replace('\n', "\r\n");
        assert_eq!(read(&lines, ResultsFormat::Tsv).unwrap(), result);
    }
    for answer in [true, false] {
        let result = QueryResult::Boolean(answer);
        let (json, xml) = (result.to_json().unwrap(), result.to_xml().unwrap());
        assert_eq!(read(&json, ResultsFormat::Json).unwrap(), result);
        assert_eq!(read(&xml, ResultsFormat::Xml).unwrap(), result);
    }
}

#[test]
fn results_of_other_programs_are_read() {
    let json = r#"{"head": {"link": ["x"], "vars": ["a", "b", "c"]}, "extra": [1],
        "results": {"distinct": false, "bindings": [
            {"b": {"type": "typed-literal", "value": "1", "datatype": "http://ex/t"},
             "a": {"value": "nodeID://b1", "type": "bnode"},
             "c": {"type": "bnode", "value": "b0"}},
            {"a": {"type": "bnode", "value": "nodeID://b1"},
             "c": {"type": "literal", "value": "x", "xml:lang": "EN",
                   "datatype": "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString"}}]}}"#;
    let xml = r#"<?xml version="1.0"?><!-- c -->
        <s:sparql xmlns:s="http://www.w3.org/2005/sparql-results#"><s:head>
        <s:variable name="a"/><s:variable name="b"/><s:variable name="c"/><s:link href="x"/>
        </s:head><s:results distinct="false"><s:result>
        <s:binding name="b"><s:literal datatype="http://ex/t"><![CDATA[1]]></s:literal></s:binding>
        <s:binding name="a"><s:bnode> nodeID://b1 </s:bnode></s:binding>
        <s:binding name="c"><s:bnode>b0</s:bnode></s:binding></s:result><s:result>
        <s:binding name="a"><s:bnode>nodeID://b1</s:bnode></s:binding>
        <s:binding name="c"><s:literal xml:lang="EN">x</s:literal></s:binding></s:result>
        </s:results></s:sparql>"#;
    // The label that RDF does not have gets one that the document does not use.
    let expected = "?a\t?b\t?c\n_:b1\t\"1\"^^<http://ex/t>\t_:b0\n_:b1\t\t\"x\"@en\n";
    for (text, format) in [(json, ResultsFormat::Json), (xml, ResultsFormat::Xml)] {
        let result = read(text, format).unwrap();
        assert_eq!(result.to_tsv().unwrap(), expected);
    }
    let tsv = "$a\t?b\n'it''\t".replace("''", "\\''") + "<<( _:x  <http://ex/p> 1.0 )>>";
    let result = read(&tsv, ResultsFormat::Tsv).unwrap();
    assert_eq!(
        result.to_tsv().unwrap(),
        "?a\t?b\n\"it'\"\t<<( _:x <http://ex/p> \"1.0\"^^<http://www.w3.org/2001/XMLSchema#decimal> )>>\n"
    );
}

#[test]
fn an_answer_of_ask_may_have_links() {
    let json = r#"{"head": {"link": ["http://ex/meta"], "vars": []}, "boolean": true}"#;
    let xml = r#"<sparql xmlns="http://www.w3.org/2005/sparql-results#"><head>
        <link href="http://ex/meta"/></head><boolean> true
        </boolean></sparql>"#;
    for (text, format) in [(json, ResultsFormat::Json), (xml, ResultsFormat::Xml)] {
        assert_eq!(read(text, format).unwrap(), QueryResult::Boolean(true));
    }
}

/// A no-break space is a character of an IRI, and none of the white space of XML.
#[test]
fn only_the_white_space_of_xml_is_no_part_of_a_term() {
    let rows = ["urn:x\u{a0}", "urn:x"].map(|iri| vec![Some(Term::iri(iri).unwrap())]);
    let result =
        QueryResult::Solutions(sparql::Solutions::new(vec!["x".into()], rows.into()).unwrap());
    let xml = result.to_xml().unwrap();
    assert_eq!(read(&xml, ResultsFormat::Xml).unwrap(), result);
    let padded = xml
        .replace("<uri>", "<uri>\n\t ")
        .replace("</uri>", " \r\n</uri>");
    assert_eq!(read(&padded, ResultsFormat::Xml).unwrap(), result);
    let blanks = padded
        .replace("urn:x", "b0")
        .replace("<uri>", "<bnode>")
        .replace("</uri>", "</bnode>");
    let tsv = read(&blanks, ResultsFormat::Xml).unwrap().to_tsv().unwrap();
    let rows: Vec<&str> = tsv.lines().skip(1).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1], "_:b0");
    assert_ne!(rows[0], rows[1]);
}

#[test]
fn malformed_results_are_errors_with_a_position() {
    use ResultsFormat::{Json, Tsv, Xml};
    let ns = "xmlns=\"http://www.w3.org/2005/sparql-results#\"";
    let head = format!("<sparql {ns}><head><variable name=\"x\"/></head>");
    let bound = |term: &str| {
        format!(
            "{head}<results><result><binding name=\"x\">{term}</binding></result></results></sparql>"
        )
    };
    let json = |term: &str| {
        format!("{{\"head\":{{\"vars\":[\"x\"]}},\"results\":{{\"bindings\":[{{\"x\":{term}}}]}}}}")
    };
    // The text, where the error is (the text that starts there) and a part of its message.
    let cases: Vec<(ResultsFormat, String, &str, &str)> = vec![
        (Json, "".into(), "", ""),
        (Json, "[]".into(), "[]", "\"head\""),
        (Json, "{\"head\":{}}".into(), "{\"head\"", "\"results\" or \"boolean\""),
        (Json, "{\"head\":{},\"boolean\":1}".into(), "1}", "true or false"),
        (Json, "{\"head\":{\"vars\":[\"x\",\"x\"]},\"results\":{\"bindings\":[]}}".into(), "\"x\"]", "twice"),
        (Json, "{\"head\":{\"vars\":[\"?x\"]},\"results\":{\"bindings\":[]}}".into(), "\"?x\"]", "?x"),
        (Json, "{\"head\":{\"vars\":[]},\"results\":{\"bindings\":[{\"y\":{\"type\":\"bnode\",\"value\":\"b\"}}]}}".into(), "{\"type\"", "not in the head"),
        (Json, "{\"head\":{\"link\":0},\"boolean\":true}".into(), "0}", "expected an array"),
        (Json, "{\"head\":{\"link\":[0]},\"boolean\":true}".into(), "0]", "expected a string"),
        (Json, "{\"head\":{\"link\":0,\"vars\":[]},\"results\":{\"bindings\":[]}}".into(), "0,", "expected an array"),
        (Json, "{\"head\":{\"vars\":42},\"boolean\":true}".into(), "42}", "expected an array"),
        (Json, "{\"head\":{\"vars\":[\"x\"]},\"boolean\":true}".into(), "\"x\"]", "no variables"),
        (Json, json("{\"type\":\"uri\",\"value\":\"a b\"}"), "\"a b\"", ""),
        (Json, json("{\"type\":\"thing\",\"value\":\"a\"}"), "\"thing\"", "unknown type"),
        (Json, json("{\"type\":\"literal\",\"value\":\"a\",\"its:dir\":\"ltr\"}"), "{\"type\"", "language"),
        (Json, json("{\"type\":\"literal\",\"value\":\"a\",\"xml:lang\":\"en\",\"datatype\":\"http://ex/t\"}"), "{\"type\"", "datatype"),
        (Json, json("{\"type\":\"uri\",\"type\":\"uri\"}"), "\"type\":\"uri\"}", "invalid JSON: duplicate key"),
        (Xml, "<sparql/>".into(), "<sparql", "namespace"),
        (Xml, format!("{head}</sparql>"), "<sparql", "<results> or <boolean>"),
        (Xml, format!("<sparql {ns}><head/><boolean>maybe</boolean></sparql>"), "<boolean>", "maybe"),
        (Xml, format!("<sparql {ns}><head><link/></head><boolean>true</boolean></sparql>"), "<link/>", "\"href\""),
        (Xml, format!("<sparql {ns}><head><link/></head><results/></sparql>"), "<link/>", "\"href\""),
        (Xml, format!("{head}<boolean>true</boolean></sparql>"), "<variable", "no variables"),
        (Xml, bound("<uri>a b</uri>"), "<uri>", ""),
        (Xml, bound("text"), "text", "text between elements"),
        (Xml, bound("<uri>http://ex/a</uri><bnode>b</bnode>"), "<bnode>", "unexpected element"),
        (Xml, bound("<literal><uri/></literal>"), "<uri/>", "in text"),
        (Xml, bound("<triple><subject><bnode>b</bnode></subject></triple>"), "<triple>", "<predicate>"),
        (Tsv, "".into(), "", "variables"),
        (Tsv, "x\n".into(), "x\n", "variable"),
        (Tsv, "?x\t?x\n".into(), "?x\n", "twice"),
        (Tsv, "?x\n1\t2\n".into(), "1\t2", "2 values for 1"),
        (Tsv, "?x\t?y\n1\n".into(), "1\n", "1 values for 2"),
        (Tsv, "\n1\n".into(), "1\n", "0 variables"),
        (Tsv, "?x\n1 2\n".into(), " 2", "after the term"),
        (Tsv, "?x\nabc\n".into(), "abc", ""),
        (Tsv, "?x\n<a>\n".into(), "<a>", ""),
        (Tsv, "?x\n\u{e9}\n".into(), "\u{e9}", ""),
        (Tsv, "?x\n\"a\n".into(), "\"a", "unterminated"),
        (Tsv, "?x\n<<( _:a _:b _:c )>>\n".into(), "_:b", "predicate"),
        (Tsv, "?x\n<<( _:a <http://ex/p> 1\n".into(), "\n", ")>>"),
    ];
    for (format, text, rest, part) in cases {
        match read(&text, format) {
            Err(Error::RdfSyntax {
                message,
                offset,
                line,
                ..
            }) => {
                assert!(
                    text[offset..].starts_with(rest),
                    "{text}: {message} at {offset}"
                );
                assert!(message.contains(part), "{text}: {message}");
                assert_eq!(line, 1 + text[..offset].matches('\n').count(), "{text}");
            }
            other => panic!("{text}: {other:?}"),
        }
    }
    for (name, part) in [("csv", "no types"), ("yaml", "unknown results format")] {
        let e = ResultsFormat::from_name(name).unwrap_err();
        assert!(e.to_string().contains(part), "{e}");
    }
}

#[test]
fn nested_and_damaged_results_do_not_crash() {
    use ResultsFormat::{Json, Tsv, Xml};
    for levels in [rdf::MAX_NESTING + 1, 100_000] {
        let wrap = |open: &str, inner: &str, close: &str| {
            [&open.repeat(levels), inner, &close.repeat(levels)].concat()
        };
        let p = "<http://ex/p>";
        let tsv = wrap(&format!("<<( _:a {p} "), "1", " )>>");
        let json = wrap(
            "{\"type\":\"triple\",\"value\":{\"subject\":{\"type\":\"bnode\",\"value\":\"a\"},\
             \"predicate\":{\"type\":\"uri\",\"value\":\"http://ex/p\"},\"object\":",
            "{\"type\":\"bnode\",\"value\":\"a\"}",
            "}}",
        );
        let xml = wrap(
            "<triple><subject><bnode>a</bnode></subject><predicate><uri>http://ex/p</uri>\
             </predicate><object>",
            "<bnode>a</bnode>",
            "</object></triple>",
        );
        for (format, text) in [
            (Tsv, format!("?x\n{tsv}\n")),
            (
                Json,
                format!(
                    "{{\"head\":{{\"vars\":[\"x\"]}},\"results\":{{\"bindings\":[{{\"x\":{json}}}]}}}}"
                ),
            ),
            (
                Xml,
                format!(
                    "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head><variable name=\"x\"/></head><results><result><binding name=\"x\">{xml}</binding></result></results></sparql>"
                ),
            ),
        ] {
            let thread = small_stack(2).spawn(move || read(&text, format).unwrap_err());
            let e = thread.unwrap().join().unwrap();
            assert!(matches!(e, Error::RdfSyntax { .. }), "{format:?}: {e}");
        }
    }
    // Any prefix, and any change of one character, is read or refused.
    let rows = terms_to_write()
        .into_iter()
        .take(14)
        .map(|t| vec![t])
        .collect();
    let result = QueryResult::Solutions(sparql::Solutions::new(vec!["x".into()], rows).unwrap());
    let mut rng = common::Rng::new(7);
    for (format, text) in [
        (Json, result.to_json().unwrap()),
        (Xml, result.to_xml().unwrap()),
        (Tsv, result.to_tsv().unwrap()),
    ] {
        let chars: Vec<char> = text.chars().collect();
        for at in 0..chars.len() {
            let prefix: String = chars[..at].iter().collect();
            let mut damaged = chars.clone();
            damaged[at] = *rng.pick(&[
                '<', '>', '"', '\\', '\t', '\n', '{', '&', '\0', '\u{e9}', '(',
            ]);
            for text in [prefix, damaged.into_iter().collect()] {
                match read(&text, format) {
                    Ok(_) | Err(Error::RdfSyntax { .. }) => {}
                    Err(e) => panic!("{text}: {e}"),
                }
            }
        }
    }
    // A small document cannot stand for a table that no memory holds.
    let names: Vec<String> = (0..4000).map(|i| format!("\"v{i}\"")).collect();
    let text = format!(
        "{{\"head\":{{\"vars\":[{}]}},\"results\":{{\"bindings\":[{}{{}}]}}}}",
        names.join(","),
        "{},".repeat(20_000)
    );
    let e = read(&text, Json).unwrap_err();
    assert!(matches!(e, Error::LimitExceeded(_)), "{e}");
}

/// A service that is another snapshot, and the queries that it gets.
fn remote(s: &Snapshot) -> (QueryOptions, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (s, log) = (s.clone(), asked.clone());
    let service = Service::new(move |_, text| {
        log.lock().unwrap().push(text.to_owned());
        let result = sparql::query(&s, text, &QueryOptions::default())?;
        Ok(result.solutions().expect("a SELECT").clone())
    });
    let options = QueryOptions {
        service: Some(service),
        ..QueryOptions::default()
    };
    (options, asked)
}

fn sorted_rows(result: &QueryResult) -> Vec<Vec<Option<String>>> {
    let row = |r: &Vec<Option<Term>>| r.iter().map(|t| t.as_ref().map(Term::to_string)).collect();
    let rows = result.solutions().unwrap().rows().iter();
    let mut rows: Vec<Vec<_>> = rows.map(row).collect();
    rows.sort();
    rows
}

/// `SERVICE` on another snapshot is what `GRAPH` is on a snapshot that holds both.
#[test]
fn a_service_gives_what_one_query_over_both_graphs_gives() {
    let patterns = [
        "?a :p ?b . SERVICE <urn:far> { ?b :q ?c }",
        "SERVICE <urn:far> { ?b :q ?c } ?a :p ?b",
        "?a :p ?b . SERVICE <urn:far> { ?a :q ?c OPTIONAL { ?c :p ?d } }",
        "?a :p ?b OPTIONAL { SERVICE <urn:far> { ?b :q ?c } }",
        "?a :p ?b OPTIONAL { SERVICE <urn:far> { ?b :q ?c } FILTER(?a != ?c) }",
        "?a :p ?b OPTIONAL { ?b :q ?c } SERVICE <urn:far> { ?c :p ?d }",
        "?a :p ?b OPTIONAL { ?b :q ?c } SERVICE <urn:far> { ?a :p ?c } SERVICE <urn:far> { ?c ?r ?d }",
        "?a :p ?b MINUS { SERVICE <urn:far> { ?b :q ?a } }",
        "?a :p ?b FILTER EXISTS { SERVICE <urn:far> { ?b :q ?c } }",
        "{ ?a :p ?b } UNION { ?b :q ?a } { SERVICE <urn:far> { ?b :p ?c } } FILTER(?a != ?c)",
        "?a :p ?b . SERVICE <urn:far> { SELECT ?b (COUNT(*) AS ?n) { ?b ?r ?c } GROUP BY ?b }",
        "?a :p ?b . SERVICE <urn:far> { ?c :q ?b FILTER(!BOUND(?a)) BIND(STR(?c) AS ?d) }",
        "?a :p ?b . BIND(<urn:far> AS ?g) SERVICE ?g { ?b :q ?c } ?c :p ?d",
        "?a :p ?b . SERVICE <urn:far> { :n1 :p :n2 }",
        "?a :p ?b . SERVICE <urn:far> { ?b :q [ :p ?c ] } FILTER(RAND() < 2)",
    ];
    let mut rng = Rng(842);
    for round in 0..30 {
        let nodes = 2 + rng.below(if round % 10 == 0 { 60 } else { 8 });
        let mut triples = |n: usize| -> String {
            let mut out = String::new();
            for _ in 0..rng.below(n) {
                let (s, o) = (rng.below(nodes), rng.below(nodes));
                let p = rng.pick(&["p", "q"]);
                let o = if rng.below(6) == 0 {
                    format!("{o}")
                } else {
                    format!(":n{o}")
                };
                out.push_str(&format!(":n{s} :{p} {o} . "));
            }
            out
        };
        let size = if round % 10 == 0 { 600 } else { 25 };
        let (near, far) = (triples(size), triples(size));
        let prefix = "PREFIX : <http://example.org/> ";
        let near_only = parse(&format!("{prefix}{near}"), Format::TriG);
        let far_only = parse(&format!("{prefix}{far}"), Format::TriG);
        let both = parse(
            &format!("{prefix}{near} <urn:far> {{ {far} }}"),
            Format::TriG,
        );
        let (options, _) = remote(&far_only);
        for pattern in patterns {
            let text = format!("{prefix}SELECT * {{ {pattern} }}");
            let found = sparql::query(&near_only, &text, &options).unwrap();
            let one = text.replace("SERVICE", "GRAPH");
            let one = sparql::query(&both, &one, &QueryOptions::default()).unwrap();
            assert_eq!(
                sorted_rows(&found),
                sorted_rows(&one),
                "{text}\n{near}\n---\n{far}"
            );
        }
    }
}

#[test]
fn plans_say_how_a_join_with_unbound_values_is_done() {
    let s = parse("<urn:a> <urn:p> <urn:b> .", Format::NTriples);
    let steps = |values: &str, run| {
        let text = format!("SELECT * {{ VALUES ?s {{ {values} }} ?s <urn:p> ?o }}");
        let plan = sparql::explain(&s, &text, &QueryOptions::default(), run).unwrap();
        let plan = plan.to_string();
        let lines: Vec<&str> = plan.lines().skip(1).collect();
        lines[..lines.len() - 2].join("\n")
    };
    // The first solution decides.
    assert_eq!(
        steps("UNDEF <urn:a>", true),
        "join on ?s  [2 rows]\n  ?s <urn:p> ?o  <- predicate <urn:p>, 1 candidate  [1 row from 1]"
    );
    assert_eq!(
        steps("<urn:a> UNDEF", true),
        "?s <urn:p> ?o  <- subject ?s where it is bound  [2 rows from 2]"
    );
    for values in ["UNDEF <urn:a>", "<urn:a> UNDEF"] {
        assert_eq!(
            steps(values, false),
            "?s <urn:p> ?o  <- subject ?s where it is bound, \
             or a join with all matches if the first solution has no value of ?s"
        );
    }
}

#[test]
fn plans_count_what_the_condition_of_an_optional_accepts() {
    let s = parse("", Format::NTriples);
    let (options, _) = remote(&s);
    for (condition, accepted) in [("?x = 1", 1), ("?x > 0", 2), ("?x > 5", 0)] {
        for group in ["VALUES ?x {1 2}", "SERVICE <urn:f> { VALUES ?x {1 2} }"] {
            let text = format!("SELECT * {{ OPTIONAL {{ {group} FILTER({condition}) }} }}");
            let plan = sparql::explain(&s, &text, &options, true).unwrap();
            let filter = plan.steps[0].steps.last().unwrap();
            assert_eq!(
                (filter.kind, filter.rows),
                ("filter", Some(accepted)),
                "{text}"
            );
            assert_eq!(plan.steps[0].rows, Some(accepted.max(1)), "{text}");
        }
    }
}

#[test]
fn plans_say_which_values_a_service_was_sent() {
    let s = parse(
        "<urn:a> <urn:p> [] . <urn:b> <urn:p> <urn:c> . <urn:c> <urn:q> 1 .",
        Format::Turtle,
    );
    let (options, asked) = remote(&s);
    let everywhere = ", with the values of ?o";
    let somewhere = ", with the values of ?o where they can be sent";
    for (before, expected) in [
        ("<urn:a> <urn:p> ?o", ""),
        ("BIND(1/0 AS ?o)", ""),
        ("<urn:b> <urn:p> ?o", everywhere),
        ("?s <urn:p> ?o", somewhere),
        ("VALUES ?o { UNDEF <urn:c> }", somewhere),
    ] {
        let text = format!("SELECT * {{ {before} SERVICE <urn:f> {{ ?o <urn:q> ?x }} }}");
        let plan = |run| sparql::explain(&s, &text, &options, run).unwrap().steps[1].clone();
        assert_eq!(
            plan(false).lookup,
            format!("asked for ?o ?x{somewhere}"),
            "{text}"
        );
        asked.lock().unwrap().clear();
        assert_eq!(
            plan(true).lookup,
            format!("asked for ?o ?x{expected}"),
            "{text}"
        );
        let asked = asked.lock().unwrap();
        let sent = asked
            .iter()
            .filter(|request| format!("{request:?}").contains("VALUES"));
        let sent = sent.count();
        assert_eq!(sent == asked.len(), expected == everywhere, "{text}");
        assert_eq!(sent == 0, expected.is_empty(), "{text}");
    }
    // `EXISTS` puts them into the pattern.
    let text =
        "SELECT * { <urn:b> <urn:p> ?o FILTER EXISTS { SERVICE <urn:f> { ?o <urn:q> ?x } } }";
    let plan = sparql::explain(&s, text, &options, true)
        .unwrap()
        .to_string();
    let lookup = "<- asked for ?x, with the values of ?o in the pattern  [1 row from 1 request]";
    assert!(plan.contains(lookup), "{plan}");
}

#[test]
fn plans_say_what_a_service_is_asked_for() {
    let near = parse(
        "PREFIX : <http://example.org/> :a :p :b, :c . :b :p :d . :far :is <urn:far> .",
        Format::Turtle,
    );
    let far = parse(
        "PREFIX : <http://example.org/> :b :q 1, 2 . :z :q 3 .",
        Format::Turtle,
    );
    let (options, asked) = remote(&far);
    let explain = |text: &str, options: &QueryOptions, run| {
        sparql::explain(&near, &format!("PREFIX : <{EX}> {text}"), options, run)
    };
    for (text, expected) in [
        (
            "SELECT * { ?s :p ?o SERVICE <urn:far> { ?o :q ?x } }",
            "\
?s :p ?o  <- predicate :p, 3 candidates  [3 rows from 3]
SERVICE <urn:far>  <- asked for ?o ?x, with the values of ?o  [2 rows from 1 request]
SELECT ?s ?o ?x  [2 rows]
standing query: not maintained, WHY",
        ),
        (
            "SELECT * { ?s :p ?o OPTIONAL { SERVICE SILENT <urn:far> { ?o :q ?x } FILTER(?x > 1) } }",
            "\
?s :p ?o  <- predicate :p, 3 candidates  [3 rows from 3]
OPTIONAL SERVICE SILENT <urn:far>  <- asked for ?o ?x, with the values of ?o  [3 rows from 1 request]
  FILTER (?x > 1)  [1 row]
SELECT ?s ?o ?x  [3 rows]
standing query: maintained",
        ),
        (
            "SELECT * { :far :is ?g SERVICE ?g { :b :q 1 } }",
            "\
:far :is ?g  <- subject :far, 1 candidate  [1 row from 1]
SERVICE ?g  <- asked whether there are solutions  [1 row from 1 request]
SELECT ?g  [1 row]
standing query: not maintained, WHY",
        ),
    ] {
        asked.lock().unwrap().clear();
        let plan = explain(text, &options, false).unwrap();
        assert!(asked.lock().unwrap().is_empty(), "{text}");
        assert!(plan.steps.iter().all(|step| step.rows.is_none()));
        let plan = explain(text, &options, true).unwrap();
        let step = &plan.steps[1];
        assert_eq!((step.kind, step.access), ("service", Some("service")));
        assert_eq!(step.tried, Some(asked.lock().unwrap().len() as u64));
        let reason = plan.reason.clone().unwrap_or_default();
        assert_eq!(plan.to_string(), expected.replace("WHY", &reason));
        // Without a function it fails as the query does, and so does the standing query.
        if !text.contains("SILENT") {
            let none = QueryOptions::default();
            let full = format!("PREFIX : <{EX}> {text}");
            let e = sparql::query(&near, &full, &none).unwrap_err().to_string();
            assert_eq!(explain(text, &none, false).unwrap_err().to_string(), e);
            assert_eq!(format!("invalid argument: {reason}"), e);
            let standing = sparql::StandingQuery::build(&near, &full, &none).unwrap_err();
            assert_eq!(standing.to_string(), e);
        }
    }
    // With SILENT the service is one solution without bindings then.
    let text = "SELECT * { ?s :p ?o SERVICE SILENT <urn:far> { ?o :q ?x } }";
    let plan = explain(text, &QueryOptions::default(), true).unwrap();
    assert_eq!(
        plan.to_string(),
        "\
SERVICE SILENT <urn:far>  <- no function to ask, one solution without bindings  [1 row from 0 requests]
?s :p ?o  <- predicate :p, 3 candidates  [3 rows from 3]
SELECT ?s ?o ?x  [3 rows]
standing query: maintained"
    );
    // Each solution that is asked about, in requests of a limited size.
    let many: String = (0..2500).map(|i| format!(":a :p :n{i} . ")).collect();
    let near = parse(&format!("PREFIX : <{EX}> {many}"), Format::Turtle);
    let text = format!("PREFIX : <{EX}> SELECT * {{ ?s :p ?o SERVICE <urn:far> {{ ?o :q ?x }} }}");
    asked.lock().unwrap().clear();
    let plan = sparql::explain(&near, &text, &options, true).unwrap();
    let requests = asked.lock().unwrap().len() as u64;
    assert!(requests > 1);
    assert_eq!(plan.steps[1].tried, Some(requests));
}

#[test]
fn a_service_gets_a_query_with_the_values_that_are_bound() {
    let near = parse(
        "PREFIX : <http://example.org/> :a :p :x, \"1\"@en--ltr . :b :p :x, _:b, <<( :a :b \"\\n\" )>> .",
        Format::Turtle,
    );
    let (options, asked) = remote(&parse("", Format::Turtle));
    let text = "BASE <http://example.org/> PREFIX : <> PREFIX a: <a#>
        SELECT ?s { ?s :p ?o . SERVICE SILENT <far> { # the pattern }
            ?o :q ?x, _:y, <z> FILTER(?x > 1) } # what follows
        }";
    sparql::query(&near, text, &options).unwrap();
    let start = "BASE <http://example.org/>\nPREFIX : <http://example.org/>\n\
        PREFIX a: <http://example.org/a#>\nSELECT ?o ?x WHERE { # the pattern }
            ?o :q ?x, _:y, <z> FILTER(?x > 1) }";
    let mut asked = std::mem::take(&mut *asked.lock().unwrap());
    // The blank node means nothing there: the solution with it asks without it.
    asked.sort_by_key(String::len);
    assert_eq!(asked[0], start);
    let values = asked[1].strip_prefix(start).unwrap();
    let values: BTreeSet<&str> = values.lines().filter(|l| !l.is_empty()).collect();
    let expected = [
        "VALUES (?o) {",
        "  (<http://example.org/x>)",
        "  (\"1\"@en--ltr)",
        "  (<<( <http://example.org/a> <http://example.org/b> \"\\n\" )>>)",
        "}",
    ];
    assert_eq!(values, expected.into_iter().collect());
    assert_eq!(asked.len(), 2);
}

/// The text of the pattern goes to the service, but a mistake in it is one of the query.
#[test]
fn the_pattern_of_a_service_is_checked_like_a_group() {
    let s = parse("", Format::NTriples);
    let never = Service::new(|_, text| panic!("asked for {text}"));
    let with = QueryOptions {
        service: Some(never),
        ..QueryOptions::default()
    };
    let none = QueryOptions::default();
    let twice = "VALUES ?x {1} BIND(2 AS ?x)";
    for (pattern, options) in [
        (format!("SERVICE <urn:f> {{ {twice} }}"), &with),
        (format!("SERVICE SILENT <urn:f> {{ {twice} }}"), &with),
        (format!("SERVICE SILENT <urn:f> {{ {twice} }}"), &none),
        (format!("SERVICE <urn:f> {{ {twice} }}"), &none),
        (
            format!("SERVICE <urn:f> {{ SERVICE <urn:g> {{ {twice} }} }}"),
            &with,
        ),
        (
            format!("OPTIONAL {{ SERVICE <urn:f> {{ {{ {twice} }} }} }}"),
            &with,
        ),
        (
            format!("FILTER EXISTS {{ SERVICE <urn:f> {{ {twice} }} }}"),
            &with,
        ),
    ] {
        let text = format!("SELECT * {{ {pattern} }} LIMIT 0");
        match sparql::query(&s, &text, options) {
            Err(Error::QuerySyntax { message, position }) => {
                assert_eq!(position, text.rfind("?x").unwrap(), "{text}: {message}");
                assert!(message.contains("already in scope"), "{text}: {message}");
            }
            other => panic!("{text}: {other:?}"),
        }
    }
    // Its scope is its own.
    let text = "SELECT * { VALUES ?x {1} SERVICE <urn:f> { BIND(2 AS ?x) } } LIMIT 0";
    let (options, _) = remote(&s);
    assert!(sparql::query(&s, text, &options).is_ok());
}

/// `EXISTS` replaces every occurrence of a variable by its value, whoever answers the pattern.
#[test]
fn a_service_inside_exists_gets_the_pattern_with_the_values() {
    let doc = "PREFIX : <http://example.org/>
        :a :p :b, :c ; :q :c ; :n 1 . :b :p :c ; :q 2, 1 . :c :n 2 ; :p :a . :p :q :a .
        :d :said <<( :a :p :b )>>, \"a \\\"b\\\"\"@en . GRAPH :g { :a :p :g . :g :q :a }";
    let s = parse(doc, Format::TriG);
    let (options, asked) = remote(&s);
    let bodies = [
        "?a :p ?x MINUS { ?a :q ?y }",
        "FILTER(?a = :a)",
        "?x :p ?y FILTER(BOUND(?a) && ?y != ?a)",
        "?x ?a ?y",
        "?x ?a ?y OPTIONAL { ?y ?a ?z }",
        "OPTIONAL { ?x ?a ?y } OPTIONAL { ?y :p ?z FILTER(?z = ?a) }",
        "?x :said <<( ?a :p ?y )>>",
        "?x :said <<( :a ?a ?y )>>",
        "?x :said <<( :a :p ?a )>>",
        "?x :said ?t FILTER(?t = <<( ?a :p :b )>> || LANG(?t) = 'en')",
        "GRAPH ?a { ?x :p ?y }",
        "GRAPH ?g { ?a :p ?y }",
        "?x (:p|^:q)+ ?a . ?a :p*/:n? ?z FILTER(?z NOT IN (?a, 1))",
        "?a !(:p|^:q) ?x",
        "?x :n ?v BIND(?v + 1 AS ?a)",
        "?x :n ?v FILTER(?v > 1) BIND(?v AS ?a) ?y :q ?w FILTER(?w >= ?v)",
        "?x :p ?y BIND(1/0 AS ?a)",
        "{ BIND(:a AS ?a) } UNION { ?a :p ?x } UNION { }",
        "VALUES (?a ?x) { (:a 1) (UNDEF 2) (:b UNDEF) } ?y :n ?x",
        "VALUES ?a { :a :b 1 :b }",
        "?x :p ?y FILTER NOT EXISTS { ?y :p ?a }",
        "?x :p ?y MINUS { ?y :p ?z FILTER EXISTS { ?a :q ?z } }",
        "{ SELECT DISTINCT ?y { ?a :p ?x . ?x :p ?y } }",
        "{ SELECT ?a { ?a :p ?x } LIMIT 1 }",
        "{ SELECT ?x { ?x :p ?y FILTER(?y = ?a) } ORDER BY ?a DESC(?y) LIMIT 2 OFFSET 1 }",
        "{ SELECT ?a (COUNT(?x) AS ?k) { ?a :p ?x } GROUP BY ?a HAVING(COUNT(*) > 1) }",
        "{ SELECT ?a (MAX(?x) AS ?k) { ?a :p ?x } GROUP BY ?a } VALUES ?k { :c }",
        "{ SELECT (?v + 1 AS ?w) (?w - 1 AS ?a) { ?x :n ?v } ORDER BY ?v LIMIT 1 }",
        "{ SELECT (COUNT(*) AS ?a) ?y { ?x :p ?y } GROUP BY ?y ORDER BY DESC(?a) ?x LIMIT 2 VALUES ?y { :c :b } }",
        "{ SELECT (COUNT(*) AS ?k) { ?x :q ?v } GROUP BY (?v AS ?z) (STR(?z) AS ?a) (?z = ?a) }",
        "{ SELECT ?k (GROUP_CONCAT(DISTINCT STR(?v) ; SEPARATOR = '\"\\n') AS ?j) { ?k :n ?v } GROUP BY ?k }",
        "{ SELECT * { ?x :n ?v } VALUES (?a ?v) { (:a 1) (1 2) (UNDEF 2) } }",
        "?x :n ?v FILTER(IF(?a = :a, -?v < +1, !(?v * 2 - 1 / ?v IN ()))) ",
        "_:x :n ?v ; :p _:y . _:y :q ?a FILTER(?v < 3) _:y :p []",
        "?v1 :n ?v2 ; :p ?a BIND(ENCODE_FOR_URI(STR(IRI('x'))) AS ?v3) FILTER(isIRI(?v1))",
        "?x :q ?v FILTER(<http://www.w3.org/2001/XMLSchema#string>(?v) = STR(?a))",
    ];
    let outer = "VALUES (?a ?k) { (:a 1) (:b 2) (:c 0) (:p 3) (:g UNDEF) (1 2) (2 1) (3 4) (UNDEF 2) (UNDEF UNDEF)
        (\"1\" 0) (\"a \\\"b\\\"\"@en 1) (<<( :a :p :b )>> 1) } BIND(?k AS ?n)";
    let base = "BASE <http://example.org/> PREFIX : <> ";
    for body in bodies {
        for body in [
            body.to_string(),
            // The same number of solutions, too.
            format!("SELECT (COUNT(*) AS ?n) {{ {body} }}"),
            format!("{{ SELECT ?a {{ {body} }} }} UNION {{ }}"),
        ] {
            for not in ["", "NOT "] {
                let ask = |pattern: &str| {
                    let text =
                        format!("{base}SELECT * {{ {outer} FILTER {not}EXISTS {{ {pattern} }} }}");
                    let rows = sparql::query(&s, &text, &options);
                    sorted_rows(&rows.unwrap_or_else(|e| {
                        panic!("{text}: {e}\n{:?}", asked.lock().unwrap().last())
                    }))
                };
                let here = ask(&body);
                let there = ask(&format!("SERVICE <urn:far> {{ {body} }}"));
                assert_eq!(there, here, "{not}EXISTS {{ {body} }}");
                let within = ask(&format!(
                    "SELECT (1 AS ?one) {{ SERVICE <urn:far> {{ {body} }} }}"
                ));
                assert_eq!(within, here, "{not}EXISTS {{ {body} }} in a subquery");
            }
        }
    }
    // A service that the service asks gets the values as well.
    asked.lock().unwrap().clear();
    let text = format!(
        "{base}ASK {{ VALUES ?a {{ :a }} FILTER EXISTS {{ SERVICE <urn:far> {{ SERVICE SILENT ?s {{ ?a ?s 1 }} }} }} }}"
    );
    sparql::query(&s, &text, &options).unwrap();
    let last = asked.lock().unwrap().pop().unwrap();
    let nested = "SERVICE SILENT ?s { <http://example.org/a> ?s \"1\"^^";
    assert!(last.contains(nested), "{last}");
    // What stands before it inside the pattern follows as `VALUES`, and an answer cannot take back a value.
    asked.lock().unwrap().clear();
    let text = format!(
        "{base}ASK {{ VALUES ?a {{ :a }} FILTER EXISTS {{ ?a :p ?x SERVICE <urn:far> {{ ?x :p ?y FILTER(?y != ?a) }} }} }}"
    );
    sparql::query(&s, &text, &options).unwrap();
    assert_eq!(
        *asked.lock().unwrap(),
        [
            "BASE <http://example.org/>\nPREFIX : <http://example.org/>\n\
          SELECT ?x ?y WHERE { ?x <http://example.org/p> ?y . FILTER ((?y != <http://example.org/a>)) }\n\
          VALUES (?x) {\n  (<http://example.org/b>)\n  (<http://example.org/c>)\n}"
        ]
    );
    let other = QueryOptions {
        service: Some(Service::new(|_, _| {
            let other = Some(Term::iri("urn:other").unwrap());
            sparql::Solutions::new(vec!["a".into()], vec![vec![other]])
        })),
        ..QueryOptions::default()
    };
    let text = "ASK { VALUES ?a { <urn:a> } FILTER EXISTS { SERVICE <urn:far> { ?a <urn:p> 1 } } }";
    assert_eq!(
        sparql::query(&s, text, &other).unwrap(),
        QueryResult::Boolean(true)
    );
    // A blank node cannot be sent: its variable stays, and the answers are joined.
    let s = parse("[] <urn:p> 1 .", Format::Turtle);
    let (options, asked) = remote(&s);
    let text = "ASK { ?a <urn:p> 1 FILTER EXISTS { SERVICE <urn:far> { ?a <urn:p> ?x } } }";
    assert_eq!(
        sparql::query(&s, text, &options).unwrap(),
        QueryResult::Boolean(false)
    );
    assert_eq!(
        *asked.lock().unwrap(),
        ["SELECT ?a ?x WHERE { ?a <urn:p> ?x }"]
    );
}

#[test]
fn a_service_is_asked_block_by_block() {
    let doc: String = (0..250)
        .map(|i| format!("<urn:s{i}> <urn:p> <urn:o{}> .\n", i % 125))
        .collect();
    let near = parse(&doc, Format::NTriples);
    let far = parse("<urn:o3> <urn:q> 1, 2 .", Format::Turtle);
    let (options, asked) = remote(&far);
    let count = |text: &str| {
        let rows = sparql::query(&near, text, &options).unwrap();
        let asked = std::mem::take(&mut *asked.lock().unwrap());
        let values = asked.iter().map(|text| text.matches("\n  (").count());
        (rows.solutions().unwrap().len(), values.collect::<Vec<_>>())
    };
    let ordered = "SELECT * { { SELECT * { ?s <urn:p> ?o } ORDER BY ?o } ";
    // Two solutions share each object.
    let query = format!("{ordered} SERVICE <urn:far> {{ ?o <urn:q> ?x }} }}");
    assert_eq!(count(&query), (4, vec![50, 50, 25]));
    let query = format!("{ordered} OPTIONAL {{ SERVICE <urn:far> {{ ?o <urn:q> ?x }} }} }}");
    assert_eq!(count(&query), (252, vec![50, 50, 25]));
    let query = format!("{ordered} SERVICE <urn:far> {{ ?a <urn:q> ?x }} }} LIMIT 3");
    assert_eq!(count(&query), (3, vec![0]));
    // Nobody is asked for the solutions of nothing.
    let query = "SELECT * { ?s <urn:none> ?o SERVICE <urn:far> { ?o <urn:q> ?x } }";
    assert_eq!(count(query), (0, vec![]));
    // The steps of a group do not recurse, however many they are.
    let many = format!(
        "SELECT * {{ {} }}",
        "SERVICE <urn:far> { <urn:o3> <urn:q> 1 } ".repeat(5_000)
    );
    let small = small_stack(1);
    let run = move || sparql::query(&far, &many, &options).unwrap();
    let rows = small.spawn(run).unwrap().join().unwrap();
    assert_eq!(rows.solutions().unwrap().len(), 1);
}

#[test]
fn the_answers_of_a_service_are_checked() {
    let near = parse(
        "<urn:a> <urn:p> <urn:b>, 1 . _:x <urn:p> _:y .",
        Format::Turtle,
    );
    let with = |answer: fn() -> chronograph_core::Result<sparql::Solutions>| QueryOptions {
        service: Some(Service::new(move |_, _| answer())),
        max_solutions: Some(5),
        ..QueryOptions::default()
    };
    let run = |text: &str, options: &QueryOptions| sparql::query(&near, text, options);
    let blank = |label| Some(Term::blank(label).unwrap());

    let failing = with(|| Err(Error::InvalidArgument("no route".into())));
    let error = run("SELECT * { SERVICE <urn:far> { ?s ?p ?o } }", &failing).unwrap_err();
    assert_eq!(error, Error::InvalidArgument("no route".into()));
    let silent = "SELECT * { ?s <urn:p> 1 SERVICE SILENT <urn:far> { ?s <urn:q> ?x } }";
    let rows = run(silent, &failing).unwrap();
    assert_eq!(
        rows.solutions().unwrap().rows(),
        [[Some(Term::iri("urn:a").unwrap()), None]]
    );
    // A computation that is to stop does stop.
    let stopped = with(|| Err(Error::Cancelled { timed_out: true }));
    assert_eq!(
        run(silent, &stopped).unwrap_err(),
        Error::Cancelled { timed_out: true }
    );

    // Only an IRI names a service.
    let named = |silent: &str| {
        format!(
            "SELECT * {{ <urn:a> <urn:p> ?g FILTER(isLiteral(?g)) SERVICE {silent} ?g {{ ?s ?p ?o }} }}"
        )
    };
    let nothing = with(|| sparql::Solutions::new(vec![], vec![]));
    assert!(
        matches!(run(&named(""), &nothing), Err(Error::InvalidArgument(m)) if m.contains("\"1\""))
    );
    assert_eq!(
        run(&named("SILENT"), &nothing)
            .unwrap()
            .solutions()
            .unwrap()
            .len(),
        1
    );
    let unbound = run("SELECT * { SERVICE ?g { ?s ?p ?o } }", &nothing);
    assert!(matches!(unbound, Err(Error::InvalidArgument(m)) if m.contains("without a value")));

    // Other columns do not count, missing ones are unbound, and too many solutions are an error.
    let other =
        with(|| sparql::Solutions::new(vec!["z".into()], vec![vec![Some(Term::iri("urn:z")?)]]));
    let rows = run("SELECT * { SERVICE <urn:far> { ?s ?p ?o } }", &other).unwrap();
    assert_eq!(rows.solutions().unwrap().rows(), [[None, None, None]]);
    let many = with(|| sparql::Solutions::new(vec!["s".into()], vec![vec![None]; 6]));
    let rows = run("SELECT * { SERVICE SILENT <urn:far> { ?s ?p ?o } }", &many);
    assert!(matches!(rows, Err(Error::LimitExceeded(_))));

    // Blank nodes are those of one answer, and none of ours.
    let ours = near
        .nodes()
        .iter()
        .find_map(|n| n.strip_prefix("_:").map(str::to_owned));
    let ours = ours.unwrap();
    let answer = vec![
        vec![blank(&ours), blank(&ours)],
        vec![blank("other"), blank(&ours)],
    ];
    let options = QueryOptions {
        service: Some(Service::new(move |_, _| {
            sparql::Solutions::new(vec!["x".into(), "y".into()], answer.clone())
        })),
        ..QueryOptions::default()
    };
    let query = "SELECT * { SERVICE <urn:a> { ?x ?p ?y } SERVICE <urn:b> { ?x2 ?p ?y2 } }";
    let query = query.replace("?x2 ?p ?y2", "?x ?p ?z");
    assert_eq!(run(&query, &options).unwrap().solutions().unwrap().len(), 0);
    let rows = run("SELECT ?x ?y { SERVICE <urn:a> { ?x ?p ?y } }", &options).unwrap();
    let rows = rows.solutions().unwrap().rows();
    assert_eq!(rows[0][0], rows[0][1]);
    assert_ne!(rows[1][0], rows[1][1]);
    assert_eq!(rows[0][0], rows[1][1]);
    assert_ne!(rows[0][0], blank(&ours));

    // Standing queries ask nobody.
    let text = "SELECT * { SERVICE <urn:far> { ?s ?p ?o } }";
    assert!(matches!(
        sparql::standing_query(&near, text, &other),
        Err(Error::InvalidArgument(_))
    ));
}

/// `LOAD` with a function that has these documents.
fn library(documents: Vec<(&'static str, Document)>) -> UpdateOptions {
    let load = Loader::new(move |iri| {
        let found = documents.iter().find(|(name, _)| *name == iri.as_str());
        let missing = || Error::InvalidArgument(format!("no document {}", iri.as_str()));
        found
            .map(|(_, document)| document.clone())
            .ok_or_else(missing)
    });
    UpdateOptions {
        load: Some(load),
        ..UpdateOptions::default()
    }
}

/// `LOAD` is `append_into` with the IRI of the document as its base.
#[test]
fn load_adds_a_document_as_append_does() {
    let document = "<> <p> _:x . _:x <q> <<( <a> <p> _:x )>> . <a> <p> <b> {| <q> 1 |} .
        GRAPH <g> { _:x <p> <../up> } GRAPH _:x { <a> <p> 2 }";
    let here = "http://example.org/dir/doc";
    let options = ParseOptions {
        base: Some(here.into()),
        ..ParseOptions::default()
    };
    let snapshot = rdf::parse(document, Format::TriG, &options, "").unwrap();
    let dataset = rdf::to_dataset(&snapshot).unwrap();
    let library = library(vec![
        (here, Document::Text(document.into(), Format::TriG)),
        ("urn:snapshot", Document::Dataset(dataset)),
    ]);
    let start = parse("_:x <urn:p> _:y . _:y <urn:p> _:x .", Format::Turtle);
    for (iri, times) in [
        (here, 1),
        (here, 2),
        ("urn:snapshot", 1),
        ("urn:snapshot", 2),
    ] {
        for start in [&start, &parse("", Format::Turtle)] {
            let (mut g, mut expected) = (start.branch(), start.branch());
            let text = vec![format!("LOAD <{iri}>"); times].join(" ; ");
            let stats = sparql::update(&mut g, &text, &library).unwrap();
            assert_eq!(stats.operations, times);
            for _ in 0..times {
                rdf::append_into(&mut expected, document, Format::TriG, &options).unwrap();
            }
            let (g, expected) = (g.commit(""), expected.commit(""));
            assert_eq!(g.content_digest(), expected.content_digest(), "{text}");
        }
    }

    // INTO is for the default graph of the document. What that puts where it is already counts once.
    let mut g = start.branch();
    let text = "LOAD <urn:doc> INTO GRAPH <urn:g>";
    let twice = "<urn:a> <urn:p> 1 . <urn:g> { <urn:a> <urn:p> 1 } <urn:h> { <urn:a> <urn:p> 1 }";
    let twice = self::library(vec![(
        "urn:doc",
        Document::Text(twice.into(), Format::TriG),
    )]);
    let stats = sparql::update(&mut g, text, &twice).unwrap();
    assert_eq!((stats.inserted, stats.deleted), (2, 0));
    let quads = rdf::to_dataset(&g.commit("")).unwrap().to_nquads();
    let ground: Vec<&str> = quads.lines().filter(|l| l.starts_with("<urn:a>")).collect();
    let one = "<urn:a> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer>";
    assert_eq!(
        ground,
        [format!("{one} <urn:g> ."), format!("{one} <urn:h> .")]
    );
}

#[test]
fn a_load_that_fails_undoes_the_request() {
    let text = |t: &str| Document::Text(t.into(), Format::Turtle);
    let library = library(vec![
        ("urn:1", text("<urn:a> <urn:p> 1 .")),
        ("urn:2", text("<urn:a> <urn:p> 2 .")),
        ("urn:bad", text("<urn:a> <urn:p> 3 . <urn:a> <urn:p")),
    ]);
    let start = parse("<urn:a> <urn:p> 0 .", Format::Turtle);
    let mut g = start.branch();
    for (third, part) in [("urn:3", "no document urn:3"), ("urn:bad", "line 1")] {
        let request = format!("LOAD <urn:1> ; LOAD <urn:2> ; LOAD <{third}>");
        let error = sparql::update(&mut g, &request, &library).unwrap_err();
        assert!(error.to_string().contains(part), "{error}");
        assert!(!g.has_uncommitted_edits());
        // Nothing of a document that is malformed further down is there.
        let mut silent = start.branch();
        let request = request.replace(
            &format!("LOAD <{third}>"),
            &format!("LOAD SILENT <{third}>"),
        );
        let stats = sparql::update(&mut silent, &request, &library).unwrap();
        assert_eq!((stats.operations, stats.inserted), (3, 2));
    }
    let stopped = UpdateOptions {
        load: Some(Loader::new(|_| Err(Error::Cancelled { timed_out: false }))),
        ..UpdateOptions::default()
    };
    let error = sparql::update(&mut g, "CLEAR ALL ; LOAD SILENT <urn:1>", &stopped).unwrap_err();
    assert_eq!(error, Error::Cancelled { timed_out: false });
    assert!(!g.has_uncommitted_edits());
}

fn updating(service: Option<Service>) -> UpdateOptions {
    UpdateOptions {
        service,
        ..UpdateOptions::default()
    }
}

/// `SERVICE` on another snapshot in `WHERE` is what `GRAPH` is in a workspace that holds both.
#[test]
fn an_update_from_a_service_is_one_from_a_graph_of_the_workspace() {
    let prologue = "PREFIX : <http://example.org/> ";
    let requests = [
        "INSERT { ?a :r ?c } WHERE { ?a :p ?b . SERVICE <urn:far> { ?b :q ?c } }",
        "DELETE { ?a :p ?b } INSERT { ?b :r [ :of ?a ] } WHERE { ?a :p ?b SERVICE <urn:far> { ?a ?r ?b } }",
        "INSERT { GRAPH :g { ?a ?r ?b } } WHERE { SERVICE <urn:far> { ?a ?r ?b } }",
        "INSERT { ?a :p ?c } WHERE { ?a :p ?b . SERVICE <urn:far> { ?b :q ?c } } ;
         DELETE { ?a :q ?b } INSERT { ?a :r ?d } WHERE { ?a :q ?b ; :p ?c . SERVICE <urn:far> { ?c :p ?d } }",
        "WITH :g INSERT { ?a :p ?b } WHERE { SERVICE <urn:far> { ?a :p ?b } } ;
         DELETE { GRAPH :g { ?a :p ?b } } WHERE { GRAPH :g { ?a :p ?b } MINUS { SERVICE <urn:far> { ?b :q ?a } } }",
    ];
    let mut inserted = 0;
    for seed in 1..=40 {
        let mut rng = Rng(seed);
        let mut triples = || -> String {
            let node = |rng: &mut Rng| format!("<http://example.org/n{}>", rng.below(6));
            (0..12)
                .map(|_| {
                    let (a, b) = (node(&mut rng), node(&mut rng));
                    let p = ["p", "q"][rng.below(2)];
                    format!("{a} <http://example.org/{p}> {b} .\n")
                })
                .collect()
        };
        let (near, far) = (triples(), triples());
        let both = format!("{near}{}", far.replace(" .\n", " <urn:far> .\n"));
        let (near, both) = (parse(&near, Format::NTriples), parse(&both, Format::NQuads));
        let service = remote(&parse(&far, Format::NTriples)).0.service;
        for request in requests {
            let mut g = near.branch();
            let text = format!("{prologue}{request}");
            let stats = sparql::update(&mut g, &text, &updating(service.clone())).unwrap();
            let mut expected = both.branch();
            let text = format!("{}; DROP GRAPH <urn:far>", text.replace("SERVICE", "GRAPH"));
            sparql::update(&mut expected, &text, &UpdateOptions::default()).unwrap();
            let (g, expected) = (g.commit(""), expected.commit(""));
            assert_eq!(nquads(&g), nquads(&expected), "seed {seed}: {request}");
            inserted += stats.inserted;
        }
    }
    assert!(inserted > 500, "{inserted}");
}

/// Each operation asks when its turn comes, with values that the ones before it have made.
#[test]
fn a_service_is_asked_about_what_the_operations_before_have_made() {
    let far = parse(
        "<urn:b> <urn:q> _:x . _:x <urn:q> <urn:c> . <urn:c> <urn:q> _:y .",
        Format::Turtle,
    );
    let (options, asked) = remote(&far);
    let mut g = parse("<urn:a> <urn:p> <urn:gone> .", Format::Turtle).branch();
    let request = "BASE <urn:x> INSERT DATA { <urn:a> <urn:p> <urn:b> } ;
        DELETE DATA { <urn:a> <urn:p> <urn:gone> } ;
        PREFIX far: <urn:> INSERT { ?s <urn:p> ?x } WHERE { ?s <urn:p> ?o SERVICE far:far { ?o far:q ?x } } ;
        INSERT { ?s <urn:p> ?x } WHERE { ?s <urn:p> ?o SERVICE <urn:far> { ?o far:q/far:q ?x } }";
    let stats = sparql::update(&mut g, request, &updating(options.service)).unwrap();
    assert_eq!((stats.operations, stats.inserted), (4, 3));
    let asked = std::mem::take(&mut *asked.lock().unwrap());
    let values: Vec<_> = asked
        .iter()
        .map(|text| text.split("\nVALUES ").nth(1).unwrap_or("none"))
        .collect();
    // The second one also asks without a value, for the blank node that the first one has brought.
    let mut sorted = values.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        ["(?o) {\n  (<urn:b>)\n}", "(?o) {\n  (<urn:b>)\n}", "none"]
    );
    assert_eq!(values[0], sorted[0]);
    assert!(
        asked[1].starts_with("BASE <urn:x>\nPREFIX far: <urn:>\n"),
        "{}",
        asked[1]
    );
    let s = g.commit("");
    let expected = "<urn:a> <urn:p> <urn:b>, _:x, <urn:c> .";
    assert_eq!(nquads(&s), nquads(&parse(expected, Format::Turtle)));
}

#[test]
fn a_service_that_fails_undoes_the_update() {
    let far = parse("<urn:b> <urn:q> 1 .", Format::Turtle);
    let service = |error: Error| {
        let far = far.clone();
        Service::new(move |iri, text| {
            if iri.as_str() == "urn:down" {
                return Err(error.clone());
            }
            let result = sparql::query(&far, text, &QueryOptions::default())?;
            Ok(result.solutions().unwrap().clone())
        })
    };
    let down = Error::InvalidArgument("no route".into());
    let stopped = Error::Cancelled { timed_out: false };
    let start = parse("<urn:a> <urn:p> <urn:b> .", Format::Turtle);
    let request = |second: &str| {
        format!(
            "INSERT {{ ?a <urn:q> ?x }} WHERE {{ ?a <urn:p> ?b SERVICE <urn:up> {{ ?b <urn:q> ?x }} }} ;
             INSERT {{ ?a <urn:r> 2 . ?a <urn:s> ?y }} WHERE {{ ?a <urn:q> ?x SERVICE {second} {{ ?x <urn:q> ?y }} }}"
        )
    };
    let mut g = start.branch();
    for (second, error) in [
        ("<urn:down>", &down),
        ("<urn:down>", &stopped),
        ("SILENT <urn:down>", &stopped),
    ] {
        let options = updating(Some(service(error.clone())));
        let failed = sparql::update(&mut g, &request(second), &options).unwrap_err();
        assert_eq!(&failed, error);
        assert!(!g.has_uncommitted_edits());
    }
    // One solution without bindings: the triple with ?y is left out.
    let ignored = request("SILENT <urn:down>");
    sparql::update(&mut g, &ignored, &updating(Some(service(down)))).unwrap();
    let expected = "<urn:a> <urn:p> <urn:b> ; <urn:q> 1 ; <urn:r> 2 .";
    assert_eq!(
        nquads(&g.commit("")),
        nquads(&parse(expected, Format::Turtle))
    );
    // Nobody to ask.
    let mut g = start.branch();
    let error = sparql::update(&mut g, &request("<urn:down>"), &updating(None)).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("SERVICE <urn:up> is not supported"),
        "{error}"
    );
    assert!(!g.has_uncommitted_edits());
}

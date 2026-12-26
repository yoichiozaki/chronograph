//! SPARQL over snapshots: the properties Chronograph adds to the W3C suite (determinism across
//! histories, annotations, named graphs as edge keys, options and errors), and updates checked
//! against an independent model: the expected dataset, computed quad by quad and loaded
//! through the RDF mapping, must have the same content digest as the updated workspace.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use chronograph_core::rdf::{self, Format, ParseOptions, Quad, Term};
use chronograph_core::sparql::{self, Query, QueryOptions, QueryResult, Update, UpdateOptions};
use chronograph_core::{Error, Graph, Snapshot, Value};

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
    // Cycles terminate.
    assert_eq!(
        select(
            &s,
            "PREFIX : <http://example.org/> SELECT ?x { :a (:p|:q)* ?x }"
        )
        .len(),
        4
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
        items[(self.next() % items.len() as u64) as usize]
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

fn reifies() -> &'static str {
    "<http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies>"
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
    // An attribute that no annotation can stand for is refused, not turned into triples.
    let pending = || {
        let mut g = base.branch();
        let (flu, virus) = ("http://example.org/flu", "http://example.org/virus");
        let attrs = [(rdf::RDF_REIFIES, Value::from("note"))];
        g.set_parallel_edge(flu, virus, "http://example.org/causedBy", 1, attrs)
            .unwrap();
        g
    };
    let mut g = pending();
    let e = sparql::update(
        &mut g,
        "INSERT DATA { [] <http://example.org/p> 2 }",
        &UpdateOptions::default(),
    );
    assert!(e.unwrap_err().to_string().contains("is reserved"));
    let after = g.commit("after");
    let expected = pending().commit("expected");
    assert_eq!(after.content_digest(), expected.content_digest());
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

/// Whether `run` takes time about linear in the size it is given: eight times the size takes
/// about 8 times as long, or 64 times if every item is compared with all before it. Other
/// processes can only slow a run down, so the fastest of up to eight runs counts.
fn grows_linearly(n: usize, run: &dyn Fn(usize) -> Duration) -> bool {
    let (mut small, mut large) = (Duration::MAX, Duration::MAX);
    (0..8).any(|_| {
        small = small.min(run(n));
        large = large.min(run(8 * n));
        large < small * 20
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

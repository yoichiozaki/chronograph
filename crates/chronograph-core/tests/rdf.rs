//! RDF interchange: the snapshot mapping, annotations as attributes, stable blank node labels,
//! imports into existing workspaces, rejected snapshots, error positions, robustness on
//! malformed input, and property tests on random datasets (round trips through every format,
//! invariance under blank node relabelling).

use std::collections::BTreeMap;
use std::sync::Arc;

use chronograph_core::rdf::{
    self, ATTRIBUTE_NAMESPACE, BaseDirection, CanonicalOptions, Dataset, Format, Iri, Literal,
    ParseOptions, Prefixes, Quad, RDF_REIFIES, RdfView, Term, TermRef, Triple, xsd,
};
use chronograph_core::{Error, Graph, Snapshot, Value, diff};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

const EX: &str = "http://example.org/";

#[test]
fn dropped_xml_properties_are_bounded_and_can_abort_an_import() {
    let text = format!(
        "<rdf:Description xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:e=\"urn:e:\">\r\n{}</rdf:Description>",
        "<e:p rdf:parseType=\"Triple\"/>\n".repeat(103)
    );
    let dropped = rdf::Dropped::default();
    let mut options = ParseOptions {
        dropped: Some(dropped.clone()),
        ..ParseOptions::default()
    };
    let data = options.parse_dataset(&text, Format::RdfXml).unwrap();
    assert!(data.quads().is_empty());
    assert_eq!(dropped.count(), 103);
    assert_eq!(dropped.entries().len(), 100);
    assert_eq!(dropped.entries()[99].line, 101);
    options.dropped = Some(rdf::Dropped::error());
    let mut graph = Graph::new_multi(true);
    let error = rdf::append_into(&mut graph, &text, Format::RdfXml, &options).unwrap_err();
    assert!(
        matches!(error, Error::RdfSyntax { line: 2, column: 6, offset, .. }
        if offset == text.find("rdf:parseType").unwrap())
    );
    assert_eq!(graph.node_count(), 0);
}

fn parse(doc: &str, format: Format) -> Snapshot {
    rdf::parse(doc, format, &ParseOptions::default(), "").unwrap_or_else(|e| panic!("{e}\n{doc}"))
}

fn ttl(doc: &str) -> Snapshot {
    parse(
        &format!("PREFIX : <{EX}>\nPREFIX a: <{ATTRIBUTE_NAMESPACE}>\n{doc}"),
        Format::Turtle,
    )
}

fn iso(a: &Dataset, b: &Dataset) -> bool {
    a.is_isomorphic(b, &CanonicalOptions::default()).unwrap()
}

/// Every writer and the canonical N-Quads give back the same snapshot.
fn assert_round_trips(s: &Snapshot) {
    let named = !rdf::to_dataset(s).unwrap().graph_names().is_empty();
    let formats: &[Format] = if named {
        &[Format::NQuads, Format::TriG]
    } else {
        &[
            Format::NTriples,
            Format::NQuads,
            Format::Turtle,
            Format::TriG,
            Format::RdfXml,
        ]
    };
    for &f in formats {
        let text = rdf::serialize(s, f, &Prefixes::new()).unwrap();
        let back = parse(&text, f);
        assert_eq!(back.content_digest(), s.content_digest(), "{f:?}:\n{text}");
    }
}

fn ex(local: &str) -> String {
    format!("{EX}{local}")
}

#[test]
fn every_triple_is_a_parallel_edge_keyed_by_its_predicate() {
    let s = ttl(r#":flu :label "Influenza"@en , "Grippe"@de ; a :Disease ; :code 42 ."#);
    assert!(s.is_multigraph() && s.is_directed());
    assert_eq!(s.node_count(), 5);
    assert_eq!(s.edge_count(), 4);
    let e = s
        .parallel_edge(&ex("flu"), "\"Influenza\"@en", &ex("label"))
        .unwrap();
    assert_eq!((e.weight, e.attrs.len()), (1, 0));
    assert!(s.has_node("\"42\"^^<http://www.w3.org/2001/XMLSchema#integer>"));
    assert!(s.has_edge(&ex("flu"), &ex("Disease")));
    let view = RdfView::new(&s).unwrap();
    assert_eq!(view.quads().len(), 4);
    assert_eq!(view.quads_with_subject(&ex("flu")).len(), 4);
    assert_eq!(
        view.quads_with_object(&ex("Disease"))[0].predicate(),
        rdf::RDF_TYPE
    );
    assert_eq!(view.quads_with_predicate(&ex("label")).len(), 2);
    assert!(view.contains(
        &ex("flu"),
        &ex("code"),
        "\"42\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        None
    ));
    assert!(!view.contains(&ex("flu"), &ex("code"), "\"42\"", None));
    assert!(view.quads_with_subject("nope").is_empty());
    assert_round_trips(&s);
}

#[test]
fn edges_with_the_same_predicate_share_their_attributes() {
    // The first two follow each other: how far a reader looks back is not promised.
    let doc = ":a :p :b , :c . :b :q :d . :d :p :a ; :q :a . :d :p :c {| a:x 1 |} .";
    let s = ttl(doc);
    let copy = Snapshot::from_bytes(&s.to_bytes()).unwrap();
    for s in [&s, &copy] {
        let map = |u: &str, v: &str| s.edge_attrs(&ex(u), &ex(v)).unwrap();
        assert!(Arc::ptr_eq(&map("a", "b"), &map("a", "c")));
        // Another predicate, two of them, an annotation.
        for (u, v) in [("b", "d"), ("d", "a"), ("d", "c")] {
            assert!(!Arc::ptr_eq(&map("a", "b"), &map(u, v)), "{u} {v}");
        }
        // An edit of one edge does not show at the others.
        let mut w = s.branch();
        let key = ex("p");
        w.set_parallel_edge(&ex("a"), &ex("b"), &key, 1, [("k", Value::Int(1))])
            .unwrap();
        let other = w.commit("").parallel_edge(&ex("a"), &ex("c"), &key);
        assert!(other.unwrap().attrs.is_empty());
        assert_eq!(s.to_bytes(), ttl(doc).to_bytes());
    }
}

#[test]
fn named_graphs_are_qualified_edge_keys_of_one_snapshot() {
    let doc =
        format!("PREFIX : <{EX}>\n:a :p :b .\n:g1 {{ :a :p :b . :a :q :c }}\n_:g {{ :a :p :b }}\n");
    let s = parse(&doc, Format::TriG);
    let records = s.parallel_edges_between(&ex("a"), &ex("b")).unwrap();
    let keys: Vec<&str> = records.iter().map(|e| &*e.key).collect();
    assert_eq!(keys.len(), 3);
    assert_eq!(keys[0], ex("p"));
    // Keys sort as strings: a blank graph name ("_:...") before an IRI ("h...").
    assert!(keys[1].starts_with(&format!("{} _:b", ex("p"))));
    assert_eq!(keys[2], format!("{} {}", ex("p"), ex("g1")));
    let view = RdfView::new(&s).unwrap();
    assert_eq!(view.graph_names().len(), 2);
    assert_eq!(view.graph(None).len(), 1);
    assert_eq!(view.graph(Some(&ex("g1"))).len(), 2);
    assert!(view.contains(&ex("a"), &ex("q"), &ex("c"), Some(&ex("g1"))));
    assert!(!view.contains(&ex("a"), &ex("q"), &ex("c"), None));
    assert_round_trips(&s);
    let e = rdf::serialize(&s, Format::Turtle, &Prefixes::new()).unwrap_err();
    assert!(e.to_string().contains("named graphs"), "{e}");
    assert!(rdf::serialize(&s, Format::NTriples, &Prefixes::new()).is_err());
}

#[test]
fn selected_graphs_write_each_triple_once_and_keep_their_reifiers() {
    let s = parse(
        r#"PREFIX : <urn:>
           :s :p :o {| :source "A" |} .
           :g { :s :p :o {| :source "B" |} . :s :q :o }
           _:other { :s :r :o }"#,
        Format::TriG,
    );
    let dataset = rdf::to_dataset(&s).unwrap();
    let blank = dataset
        .graph_names()
        .into_iter()
        .find(|g| g.as_iri().is_none())
        .unwrap()
        .to_node_id();
    let options = CanonicalOptions::default();
    let prefixes = Prefixes::new();
    for names in [
        vec![None],
        vec![Some("urn:g")],
        vec![Some(blank.as_str())],
        vec![Some("urn:absent")],
        vec![None, Some("urn:g")],
    ] {
        let selection = rdf::Graphs::union(names.iter().copied()).unwrap();
        let graph = rdf::GraphSelection::Selected(selection);
        let expected = Dataset::from_quads(dataset.quads().iter().filter_map(|q| {
            let name = q.graph().map(Term::to_node_id);
            names.contains(&name.as_deref()).then(|| {
                Quad::new(
                    q.subject().clone(),
                    q.predicate().clone(),
                    q.object().clone(),
                    None,
                )
                .unwrap()
            })
        }));
        let canonical = expected.canonicalize(&options).unwrap();
        assert_eq!(
            rdf::canonicalize_graph(&s, &options, graph.clone())
                .unwrap()
                .nquads(),
            canonical.nquads()
        );
        assert_eq!(
            dataset
                .canonicalize_graph(&options, graph.clone())
                .unwrap()
                .nquads(),
            canonical.nquads()
        );
        for format in [
            Format::NTriples,
            Format::NQuads,
            Format::Turtle,
            Format::RdfXml,
        ] {
            for text in [
                rdf::serialize_graph(&s, format, &prefixes, graph.clone()).unwrap(),
                rdf::write_graph(&dataset, format, &prefixes, graph.clone()).unwrap(),
            ] {
                if matches!(format, Format::NTriples | Format::NQuads) {
                    assert_eq!(text, expected.to_nquads());
                }
                assert!(iso(
                    &rdf::parse_dataset(&text, format, None).unwrap(),
                    &expected
                ));
            }
        }
    }
    let union = rdf::to_dataset_graph(&s, rdf::GraphSelection::Union).unwrap();
    assert_eq!(union.len(), 7);
    assert!(union.graph_names().is_empty());
    assert_eq!(union, *dataset.select_graph(rdf::GraphSelection::Union));
}

fn attrs_of(s: &Snapshot, u: &str, v: &str, key: &str) -> BTreeMap<String, Value> {
    let e = s.parallel_edge(u, v, key).unwrap();
    e.attrs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn value_object(entries: &[(&str, &str)]) -> Value {
    Value::Map(Arc::new(
        entries
            .iter()
            .map(|(k, v)| (Arc::from(*k), Value::Str(Arc::from(*v))))
            .collect(),
    ))
}

#[test]
fn literal_annotations_become_edge_attributes() {
    let s = ttl(r#":flu :causedBy :virus {|
            a:source "ICD-11" ; a:confidence 9.0E-1 ; a:approx 0.9e0 ; a:checked true ; a:rank 3 ;
            a:big 123456789012345678901234567890 ; a:ratio 0.5 ; a:when "2024-01-02"^^<http://www.w3.org/2001/XMLSchema#date> ;
            a:note "nota"@IT ; a:dir "x"@ar--rtl ; a:odd "+1"^^<http://www.w3.org/2001/XMLSchema#integer> ;
            <http://purl.org/dc/terms/source> "dc" ; a:with%20space "s"
        |} ."#);
    assert_eq!(s.node_count(), 2, "the reifier is folded away");
    let got = attrs_of(&s, &ex("flu"), &ex("virus"), &ex("causedBy"));
    let expected: BTreeMap<String, Value> = [
        ("source", Value::from("ICD-11")),
        ("confidence", Value::Float(0.9)),
        // Only canonical forms map to native values; others keep their lexical form.
        (
            "approx",
            value_object(&[("@type", xsd::DOUBLE), ("@value", "0.9e0")]),
        ),
        ("checked", Value::Bool(true)),
        ("rank", Value::Int(3)),
        (
            "big",
            value_object(&[
                ("@type", xsd::INTEGER),
                ("@value", "123456789012345678901234567890"),
            ]),
        ),
        (
            "ratio",
            value_object(&[("@type", xsd::DECIMAL), ("@value", "0.5")]),
        ),
        (
            "when",
            value_object(&[("@type", xsd::DATE), ("@value", "2024-01-02")]),
        ),
        (
            "note",
            value_object(&[("@language", "it"), ("@value", "nota")]),
        ),
        (
            "dir",
            value_object(&[("@direction", "rtl"), ("@language", "ar"), ("@value", "x")]),
        ),
        (
            "odd",
            value_object(&[("@type", xsd::INTEGER), ("@value", "+1")]),
        ),
        ("http://purl.org/dc/terms/source", Value::from("dc")),
        ("with space", Value::from("s")),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    assert_eq!(got, expected);
    assert_round_trips(&s);
    // Turtle output shows the annotation block again.
    let text = rdf::serialize(&s, Format::Turtle, &Prefixes::new()).unwrap();
    assert!(
        text.contains("/virus> {| <http://purl.org/dc/terms/source> \"dc\" ;"),
        "{text}"
    );
    assert!(
        text.contains("attr:big 123456789012345678901234567890 ;"),
        "{text}"
    );
    assert!(text.contains("attr:with%20space \"s\""), "{text}");
}

#[test]
fn annotations_that_cannot_be_attributes_stay_triples() {
    for doc in [
        // An IRI reifier.
        r#":s :p :o ~ :r {| a:x "1" |} ."#,
        // Two blank reifiers of one triple.
        r#":s :p :o {| a:x "1" |} {| a:x "2" |} ."#,
        // A property with an IRI value.
        r#":s :p :o {| a:x :y |} ."#,
        // A property used twice.
        r#":s :p :o {| a:x "1" , "2" |} ."#,
        // A reifier without properties.
        r#":s :p :o ~ ."#,
        // A reifier that is also an object.
        r#":s :p :o ~ _:r {| a:x "1" |} . :z :q _:r ."#,
        // A triple that is reified but not asserted.
        r#"<< :s :p :o >> a:x "1" ."#,
        // A reifier mentioned in another triple term.
        r#":s :p :o ~ _:r {| a:x "1" |} . :z :q <<( _:r a:x "1" )>> ."#,
    ] {
        let s = ttl(doc);
        let quads = rdf::to_dataset(&s).unwrap();
        let reified = quads
            .quads()
            .iter()
            .filter(|q| q.predicate().as_str() == RDF_REIFIES)
            .count();
        assert!(reified >= 1, "{doc}: the reifier must stay a triple");
        for e in s.parallel_edges().unwrap() {
            assert!(e.attrs.is_empty(), "{doc}: {e:?}");
        }
        assert_round_trips(&s);
    }
    // A blank reifier in another graph than its triple is not folded either.
    let s = parse(
        &format!(
            "PREFIX : <{EX}>\n:g {{ :s :p :o }}\n_:r <{RDF_REIFIES}> <<( :s :p :o )>> ; :x \"1\" ."
        ),
        Format::TriG,
    );
    assert!(
        s.parallel_edges()
            .unwrap()
            .iter()
            .all(|e| e.attrs.is_empty())
    );
    assert_round_trips(&s);
}

#[test]
fn nested_annotations_fold_the_innermost_only() {
    let s = ttl(r#":s :p :o {| a:by :alice {| a:since "2020" |} |} ."#);
    // The outer reifier has an IRI-valued property: it stays; the inner annotation folds.
    let view = RdfView::new(&s).unwrap();
    let inner: Vec<_> = view
        .quads_with_predicate(&format!("{ATTRIBUTE_NAMESPACE}by"))
        .to_vec();
    assert_eq!(inner.len(), 1);
    assert_eq!(inner[0].annotations().len(), 1);
    assert_round_trips(&s);
}

fn multigraph() -> Graph {
    Graph::new_multi(true)
}

#[test]
fn snapshots_rdf_cannot_represent_are_rejected_with_a_reason() {
    let p = ex("p");
    let check = |g: &mut Graph, needle: &str| {
        let s = g.commit("");
        let e = rdf::serialize(&s, Format::NQuads, &Prefixes::new()).unwrap_err();
        assert!(e.to_string().contains(needle), "{needle:?} not in {e}");
    };
    // Undirected or simple graphs.
    let mut g = Graph::new_multi(false);
    g.add_nodes([ex("a"), ex("b")]).unwrap();
    let s = g.commit("");
    assert_eq!(
        rdf::serialize(&s, Format::NQuads, &Prefixes::new()),
        Err(Error::RequiresDirected)
    );
    let s = Graph::directed().commit("");
    assert_eq!(
        rdf::serialize(&s, Format::NQuads, &Prefixes::new()),
        Err(Error::RequiresMultigraph)
    );
    // An isolated node.
    let mut g = multigraph();
    g.add_node(&ex("alone")).unwrap();
    check(&mut g, "no triples");
    // A node that is not a term.
    let mut g = multigraph();
    g.add_nodes(["Tokyo", "Osaka"]).unwrap();
    g.add_parallel_edge("Tokyo", "Osaka", Some(&p), 1, Vec::<(&str, Value)>::new())
        .unwrap();
    check(&mut g, "not an RDF term");
    // Node attributes.
    let mut g = multigraph();
    g.add_nodes([ex("a"), ex("b")]).unwrap();
    g.add_parallel_edge(&ex("a"), &ex("b"), Some(&p), 1, Vec::<(&str, Value)>::new())
        .unwrap();
    g.set_node_attr(&ex("a"), "color", "red").unwrap();
    check(&mut g, "node attributes");
    // A weight other than 1.
    let mut g = multigraph();
    g.add_nodes([ex("a"), ex("b")]).unwrap();
    g.add_parallel_edge(&ex("a"), &ex("b"), Some(&p), 7, Vec::<(&str, Value)>::new())
        .unwrap();
    check(&mut g, "weight 7");
    // A key that is not a predicate IRI, or a bad graph name.
    for (key, needle) in [
        ("likes", "not a predicate IRI"),
        ("http://ex/p \"g\"", "graph name"),
    ] {
        let mut g = multigraph();
        g.add_nodes([ex("a"), ex("b")]).unwrap();
        g.add_parallel_edge(
            &ex("a"),
            &ex("b"),
            Some(key),
            1,
            Vec::<(&str, Value)>::new(),
        )
        .unwrap();
        check(&mut g, needle);
    }
    // A literal subject.
    let mut g = multigraph();
    g.add_nodes(["\"x\"", &ex("b")]).unwrap();
    g.add_parallel_edge("\"x\"", &ex("b"), Some(&p), 1, Vec::<(&str, Value)>::new())
        .unwrap();
    check(&mut g, "can be subjects");
    // Attribute values without a literal form.
    for (value, needle) in [
        (Value::List(Arc::from(vec![Value::Int(1)])), "lists"),
        (
            value_object(&[("@value", "1"), ("@type", xsd::INTEGER)]),
            "normal form",
        ),
        (
            value_object(&[("@value", "x"), ("@language", "EN")]),
            "normal form",
        ),
        (value_object(&[("@value", "x")]), "needs"),
        (Value::Float(f64::from_bits(0x7ff8_0000_0000_0001)), "NaN"),
    ] {
        let mut g = multigraph();
        g.add_nodes([ex("a"), ex("b")]).unwrap();
        g.add_parallel_edge(&ex("a"), &ex("b"), Some(&p), 1, [("k", value)])
            .unwrap();
        check(&mut g, needle);
    }
    // A key that would read back as another key.
    let mut g = multigraph();
    g.add_nodes([ex("a"), ex("b")]).unwrap();
    let ambiguous = format!("{ATTRIBUTE_NAMESPACE}source");
    g.add_parallel_edge(
        &ex("a"),
        &ex("b"),
        Some(&p),
        1,
        [(ambiguous.as_str(), Value::from("x"))],
    )
    .unwrap();
    check(&mut g, "use \"source\"");
}

#[test]
fn the_property_of_reifiers_is_no_attribute_key() {
    let annotated = |key: &str| {
        let mut g = multigraph();
        g.add_nodes([ex("a"), ex("b")]).unwrap();
        g.add_parallel_edge(
            &ex("a"),
            &ex("b"),
            Some(&ex("p")),
            1,
            [(key, Value::from("note"))],
        )
        .unwrap();
        g.commit("")
    };
    // Every other absolute IRI is the key of an attribute, also in the same namespace.
    for key in [
        rdf::RDF_TYPE,
        "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies2",
        "http://www.w3.org/1999/02/22-rdf-syntax-ns#Reifies",
    ] {
        assert_round_trips(&annotated(key));
    }
    // The reifier would have two values of rdf:reifies, which are not read as an annotation.
    let s = annotated(RDF_REIFIES);
    let mut errors: Vec<Error> = [
        Format::NTriples,
        Format::NQuads,
        Format::Turtle,
        Format::TriG,
    ]
    .iter()
    .map(|&f| rdf::serialize(&s, f, &Prefixes::new()).unwrap_err())
    .collect();
    errors.push(rdf::to_dataset(&s).unwrap_err());
    errors.push(rdf::canonicalize(&s, &CanonicalOptions::default()).unwrap_err());
    for e in errors {
        let e = e.to_string();
        assert!(e.contains(&ex("p")) && e.contains("is reserved"), "{e}");
    }
}

#[test]
fn snapshots_built_with_the_graph_api_round_trip() {
    let mut g = multigraph();
    let (a, b, lit) = (ex("a"), "_:b1", "\"Grüße\\n\"@de");
    g.add_nodes([a.as_str(), b, lit]).unwrap();
    g.add_parallel_edge(
        &a,
        b,
        Some(&ex("p")),
        1,
        [
            ("source", Value::from("api")),
            ("score", Value::Float(-0.0)),
        ],
    )
    .unwrap();
    g.add_parallel_edge(
        b,
        lit,
        Some(&format!("{} {}", ex("p"), ex("g"))),
        1,
        Vec::<(&str, Value)>::new(),
    )
    .unwrap();
    let s = g.commit("built");
    let text = rdf::serialize(&s, Format::NQuads, &Prefixes::new()).unwrap();
    let back = parse(&text, Format::NQuads);
    // Blank nodes get stable labels, so compare the RDF, then the round trip of the result.
    assert!(iso(
        &rdf::to_dataset(&back).unwrap(),
        &rdf::to_dataset(&s).unwrap()
    ));
    let attrs = attrs_of(&back, &a, &back.neighbors(&a).unwrap()[0].0, &ex("p"));
    assert_eq!(attrs["score"], Value::Float(-0.0));
    assert_eq!(attrs["source"], Value::from("api"));
    assert_round_trips(&back);
}

/// A workspace with these triples of the graph `graph`, whose first one has the attribute
/// `k = "v"`. Terms are node IDs.
fn annotated_first(triples: &[(&str, &str, &str)], graph: Option<&str>) -> Snapshot {
    let mut g = multigraph();
    for (i, (s, p, o)) in triples.iter().enumerate() {
        for n in [s, o] {
            if !g.has_node(n) {
                g.add_node(n).unwrap();
            }
        }
        let key = graph.map_or(p.to_string(), |g| format!("{p} {g}"));
        let attrs = (i == 0).then(|| ("k", Value::from("v")));
        g.add_parallel_edge(s, o, Some(&key), 1, attrs).unwrap();
    }
    g.commit("")
}

#[test]
fn reifier_labels_are_new_wherever_blank_nodes_occur() {
    let reifies = format!("<{RDF_REIFIES}>");
    let note = |graph: &str| {
        format!(
            "_:new {reifies} <<( <urn:s> <urn:p> <urn:o> )>>{graph} .\n\
             _:new <{ATTRIBUTE_NAMESPACE}k> \"v\"{graph} .\n"
        )
    };
    let first = ("urn:s", "urn:p", "urn:o");
    // The label of the reifier when nothing is in its way.
    let label = |graph: Option<&str>| {
        let s = annotated_first(&[first], graph);
        let nq = rdf::serialize(&s, Format::NQuads, &Prefixes::new()).unwrap();
        let line = nq.lines().find(|l| l.contains(&reifies)).unwrap();
        line.split(' ').next().unwrap().to_string()
    };
    let plain = label(None);
    assert!(plain.starts_with("_:r") && plain.len() == 35, "{plain}");
    for (object, expected) in [
        (format!("<<( {plain} <urn:q> <urn:z> )>>"), "x1"),
        (
            format!("<<( <urn:z> <urn:q> <<( <urn:z> <urn:q> {plain} )>> )>>"),
            "x1",
        ),
        (format!("<<( {plain}x1 <urn:q> {plain} )>>"), "x2"),
        (format!("<<( {plain}x1 <urn:q> <urn:z> )>>"), ""),
        (plain.clone(), "x1"),
    ] {
        let s = annotated_first(&[first, ("urn:s", "urn:has", &object)], None);
        let d = rdf::to_dataset(&s).unwrap();
        let nq = d.to_nquads();
        assert!(nq.contains(&format!("{plain}{expected} {reifies}")), "{nq}");
        let doc = format!(
            "<urn:s> <urn:p> <urn:o> .\n<urn:s> <urn:has> {object} .\n{}",
            note("")
        );
        let wanted = rdf::parse_dataset(&doc, Format::NQuads, None).unwrap();
        assert!(iso(&d, &wanted), "{nq}");
        // The annotation folds back into the attribute.
        let back = parse(&nq, Format::NQuads);
        assert_eq!(back.parallel_edge_count().unwrap(), 2);
        let attrs = attrs_of(&back, "urn:s", "urn:o", "urn:p");
        assert_eq!(attrs, BTreeMap::from([("k".into(), Value::from("v"))]));
        assert_round_trips(&back);
    }
    // The name of a graph is a blank node too, without being a node.
    let named = label(Some("_:g"));
    let other = annotated_first(&[first], Some("_:g"));
    let mut g = other.branch();
    g.add_parallel_edge(
        "urn:s",
        "urn:o",
        Some(&format!("urn:p {named}")),
        1,
        Vec::<(&str, Value)>::new(),
    )
    .unwrap();
    let nq = rdf::to_dataset(&g.commit("")).unwrap().to_nquads();
    assert!(nq.contains(&format!("{named}x1 {reifies}")), "{nq}");
}

#[test]
fn isomorphic_documents_give_equal_snapshots() {
    let a = ttl(r#":x :p [ :q "1" ; :r ( :e [ :f :g ] ) ] ; :s _:k . _:k :t _:k ."#);
    let b = parse(
        &format!(
            "_:z9 <{0}t> _:z9 .\n_:l2 <http://www.w3.org/1999/02/22-rdf-syntax-ns#rest> <http://www.w3.org/1999/02/22-rdf-syntax-ns#nil> .\n\
             <{0}x> <{0}s> _:z9 .\n_:n <{0}f> <{0}g> .\n_:l1 <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> <{0}e> .\n\
             _:l1 <http://www.w3.org/1999/02/22-rdf-syntax-ns#rest> _:l2 .\n_:l2 <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> _:n .\n\
             <{0}x> <{0}p> _:m .\n_:m <{0}q> \"1\" .\n_:m <{0}r> _:l1 .\n",
            EX
        ),
        Format::NTriples,
    );
    assert_eq!(a.content_digest(), b.content_digest());
    assert_eq!(a.nodes(), b.nodes());
}

#[test]
fn unchanged_blank_node_components_keep_their_labels() {
    let v1 = ttl(r#":a :p [ :q 1 ] . :b :p [ :q 2 ; :r ( :x :y ) ] . :c :p [ :q 3 ] ."#);
    let v2 = ttl(
        r#":a :p [ :q 1 ] . :b :p [ :q 2 ; :r ( :x :z ) ] . :c :p [ :q 3 ] . :d :p [ :q 4 ] ."#,
    );
    let blanks = |s: &Snapshot| -> Vec<String> {
        s.nodes()
            .iter()
            .filter(|n| n.starts_with("_:"))
            .map(|n| n.to_string())
            .collect()
    };
    let (b1, b2) = (blanks(&v1), blanks(&v2));
    let kept: Vec<&String> = b1.iter().filter(|l| b2.contains(l)).collect();
    // The components of :a and :c are unchanged; the one of :b (its list) changed.
    assert_eq!(kept.len(), 2, "{b1:?} vs {b2:?}");
    for l in &b1 {
        assert!(rdf::is_blank_node_label(&l[2..]));
        assert!(l.starts_with("_:b") && l.len() >= 35, "{l}");
    }
    // Isomorphic copies are told apart by a copy number.
    let copies = ttl(r#":a :p [ :q 1 ] , [ :q 1 ] , [ :q 1 ] ."#);
    let labels = blanks(&copies);
    assert_eq!(labels.len(), 3);
    assert_eq!(labels.iter().filter(|l| l.contains('x')).count(), 2);
}

#[test]
fn a_new_release_imported_into_a_workspace_is_its_triple_level_change() {
    let release1 = format!(
        "PREFIX : <{EX}>\nPREFIX a: <{ATTRIBUTE_NAMESPACE}>\n\
         :flu :label \"Influenza\"@en ; :causedBy :virus {{| a:source \"v1\" |}} ; :sub [ :q 1 ] .\n\
         :cold :label \"Cold\"@en .\n"
    );
    let release2 = format!(
        "PREFIX : <{EX}>\nPREFIX a: <{ATTRIBUTE_NAMESPACE}>\n\
         :flu :label \"Influenza\"@en ; :causedBy :virus {{| a:source \"v2\" |}} ; :sub [ :q 1 ] .\n\
         :covid :label \"COVID-19\"@en .\n"
    );
    let options = ParseOptions::default();
    let mut g = multigraph();
    rdf::load_into(&mut g, &release1, Format::Turtle, &options).unwrap();
    let v1 = g.commit("release 1");
    assert_eq!(
        v1.content_digest(),
        parse(&release1, Format::Turtle).content_digest()
    );
    rdf::load_into(&mut g, &release2, Format::Turtle, &options).unwrap();
    let v2 = g.commit("release 2");
    assert_eq!(
        v2.content_digest(),
        parse(&release2, Format::Turtle).content_digest()
    );
    let d = diff(&v1, &v2).unwrap();
    let added: Vec<&str> = d.added_nodes.iter().map(|n| &**n).collect();
    let removed: Vec<&str> = d.removed_nodes.iter().map(|n| &**n).collect();
    assert_eq!(added, vec!["\"COVID-19\"@en".to_string(), ex("covid")]);
    assert_eq!(removed, vec!["\"Cold\"@en".to_string(), ex("cold")]);
    // Edges: :cold's label removed and :covid's added; the annotation changed in place.
    assert_eq!(d.added_edges.len(), 1);
    assert_eq!(d.removed_edges.len(), 1);
    assert!(d.weight_changes.is_empty() && d.node_attr_changes.is_empty());
    let changed: Vec<_> = d
        .edge_attr_changes
        .iter()
        .filter(|(u, _, _, before, after)| **u == ex("flu") && before.is_some() && after.is_some())
        .collect();
    assert_eq!(changed.len(), 1, "{:?}", d.edge_attr_changes);
    assert_eq!(d.edge_attr_changes.len(), 3, "{:?}", d.edge_attr_changes);
    // Importing the same release again changes nothing.
    rdf::load_into(&mut g, &release2, Format::Turtle, &options).unwrap();
    let v3 = g.commit("again");
    assert!(diff(&v2, &v3).unwrap().is_empty());
}

#[test]
fn imports_are_all_or_nothing_and_replace_foreign_content() {
    let mut g = multigraph();
    g.add_nodes([ex("a"), ex("b")]).unwrap();
    g.add_parallel_edge(
        &ex("a"),
        &ex("b"),
        Some(&ex("p")),
        5,
        [("w", Value::Int(1))],
    )
    .unwrap();
    g.add_parallel_edge(
        &ex("a"),
        &ex("b"),
        Some(&ex("q")),
        1,
        Vec::<(&str, Value)>::new(),
    )
    .unwrap();
    g.set_node_attr(&ex("a"), "color", "red").unwrap();
    let before = g.commit("before");
    let mut w = before.branch();
    let bad = format!("<{EX}a> <{EX}p> <{EX}b> .\n<{EX}a> <{EX}p> .\n");
    let e = rdf::load_into(&mut w, &bad, Format::NTriples, &ParseOptions::default()).unwrap_err();
    assert_eq!(e.rdf_position().map(|p| p.0), Some(2));
    assert!(!w.has_uncommitted_edits());
    let good = format!("<{EX}a> <{EX}p> <{EX}b> .\n");
    rdf::load_into(&mut w, &good, Format::NTriples, &ParseOptions::default()).unwrap();
    let after = w.commit("after");
    assert_eq!(
        after.content_digest(),
        parse(&good, Format::NTriples).content_digest()
    );
    assert!(after.node_attrs(&ex("a")).unwrap().is_empty());
    assert_eq!(after.weight(&ex("a"), &ex("b")).unwrap(), 1);
    let mut simple = Graph::directed();
    assert_eq!(
        rdf::load_into(
            &mut simple,
            &good,
            Format::NTriples,
            &ParseOptions::default()
        ),
        Err(Error::RequiresMultigraph)
    );
}

fn append(g: &mut Graph, doc: &str, format: Format) {
    rdf::append_into(g, doc, format, &ParseOptions::default())
        .unwrap_or_else(|e| panic!("{e}\n{doc}"));
}

#[test]
fn appended_documents_keep_their_blank_nodes_apart() {
    // Every place of a blank node, with the same labels in both documents.
    let doc = |name: &str| {
        format!(
            "_:p <urn:name> \"{name}\" .\n<urn:s> <urn:p> _:p .\n\
             <urn:s> <urn:says> <<( _:t <urn:q> <<( <urn:s> <urn:q> _:t )>> )>> .\n\
             <urn:s> <urn:in> <urn:o> _:graph .\n<urn:s> <urn:in> <urn:o> .\n\
             <urn:s> <urn:in> <urn:o> <urn:graph> .\n"
        )
    };
    let mut g = multigraph();
    append(&mut g, &doc("Ann"), Format::NQuads);
    let first = g.commit("first");
    let alone = parse(&doc("Ann"), Format::NQuads);
    assert_eq!(first.content_digest(), alone.content_digest());
    append(&mut g, &doc("Ben"), Format::NQuads);
    let both = g.commit("both");
    let apart = |doc: String, mark: &str| doc.replace("_:", &format!("_:{mark}"));
    let merged = apart(doc("Ann"), "first") + &apart(doc("Ben"), "second");
    assert_eq!(
        both.content_digest(),
        parse(&merged, Format::NQuads).content_digest()
    );
    // Four statements with blank nodes per document, and the two ground ones once.
    assert_eq!(rdf::to_dataset(&both).unwrap().len(), 2 * 4 + 2);
    assert_eq!(rdf::to_dataset(&both).unwrap().blank_node_count(), 2 * 3);
    // The first document's content stayed as it was.
    let change = diff(&first, &both).unwrap();
    assert!(change.removed_nodes.is_empty() && change.removed_edges.is_empty());
    let added = change.edge_attr_changes.iter();
    assert!(added.clone().all(|(_, _, _, before, _)| before.is_none()));
    assert_eq!(added.count(), 4);

    // Ground statements are a set; a second person with the same properties is another one.
    append(&mut g, "<urn:s> <urn:in> <urn:o> .", Format::NTriples);
    let same = g.commit("known");
    assert!(diff(&both, &same).unwrap().is_empty());
    append(&mut g, "_:x <urn:name> \"Ann\" .", Format::NTriples);
    let blank = |s: &Snapshot| s.nodes().iter().filter(|n| n.starts_with("_:")).count();
    assert_eq!(blank(&g.commit("another Ann")), blank(&same) + 1);
}

#[test]
fn appended_documents_have_their_own_base_and_prefixes() {
    let mut g = multigraph();
    for (base, prefix) in [
        ("http://one/", "http://one/ns#"),
        ("http://two/", "urn:two:"),
    ] {
        let options = ParseOptions {
            base: Some(base.into()),
            ..ParseOptions::default()
        };
        let doc = format!("PREFIX : <{prefix}>\n<doc> :p <#x> , _:b .");
        rdf::append_into(&mut g, &doc, Format::Turtle, &options).unwrap();
    }
    let s = g.commit("");
    for (u, v, key) in [
        ("http://one/doc", "http://one/#x", "http://one/ns#p"),
        ("http://two/doc", "http://two/#x", "urn:two:p"),
    ] {
        assert!(s.parallel_edge(u, v, key).is_ok(), "{u}");
    }
    assert_eq!(s.edge_count(), 4);
}

#[test]
fn appended_annotations_follow_the_mapping() {
    let note = |graph: &str, value: &str| {
        let triple = format!("<urn:s> <urn:p> <urn:o> {{| <urn:source> \"{value}\" |}} .");
        match graph {
            "" => triple,
            g => format!("{g} {{ {triple} }}"),
        }
    };
    let source = |s: &Snapshot, key: &str| {
        let e = s.parallel_edge("urn:s", "urn:o", key).unwrap();
        e.attrs.get("urn:source").cloned()
    };
    // Another graph has another annotation.
    let mut g = multigraph();
    append(&mut g, &note("", "A"), Format::TriG);
    append(&mut g, &note("<urn:g>", "B"), Format::TriG);
    let s = g.commit("two graphs");
    assert_eq!(source(&s, "urn:p"), Some("A".into()));
    assert_eq!(source(&s, "urn:p urn:g"), Some("B".into()));
    // An annotation of a triple that was there without one, and one that waited for its triple.
    let mut g = multigraph();
    append(&mut g, "<urn:s> <urn:p> <urn:o> .", Format::TriG);
    append(&mut g, &note("", "A"), Format::TriG);
    assert_eq!(source(&g.commit(""), "urn:p"), Some("A".into()));
    let mut g = multigraph();
    let reified = "<< <urn:s> <urn:p> <urn:o> >> <urn:source> \"A\" .";
    append(&mut g, reified, Format::Turtle);
    assert_eq!(g.commit("").nodes().len(), 3, "a reifier with its triples");
    append(&mut g, "<urn:s> <urn:p> <urn:o> .", Format::NTriples);
    assert_eq!(source(&g.commit(""), "urn:p"), Some("A".into()));
    // Two annotations of one triple are two reifiers, as in one document with both.
    let mut g = multigraph();
    append(&mut g, &note("", "A"), Format::TriG);
    append(&mut g, &note("", "B"), Format::TriG);
    let s = g.commit("two sources");
    let one = note("", "A") + &note("", "B");
    assert_eq!(
        s.content_digest(),
        parse(&one, Format::TriG).content_digest()
    );
    assert_eq!(source(&s, "urn:p"), None);
    let view = RdfView::new(&s).unwrap();
    let sources = view.quads_with_predicate("urn:source");
    let sources: Vec<&str> = sources.iter().map(|q| q.object()).collect();
    assert_eq!(sources, ["\"A\"", "\"B\""]);
}

#[test]
fn failed_appends_change_nothing() {
    let base = parse("<urn:a> <urn:p> _:x .", Format::NTriples);
    // Uncommitted changes, which every failure must keep.
    let pending = || {
        let mut g = base.branch();
        g.add_node("urn:b").unwrap();
        g.add_parallel_edge("urn:a", "urn:b", Some("urn:q"), 1, [("k", Value::Int(1))])
            .unwrap();
        g
    };
    let expected = pending().commit("").content_digest();
    let clique: String = (0..6)
        .flat_map(|i| (0..6).filter(move |&j| i != j).map(move |j| (i, j)))
        .map(|(i, j)| format!("_:n{i} <urn:p> _:n{j} .\n"))
        .collect();
    let limited = ParseOptions {
        work_limit: Some(50),
        ..ParseOptions::default()
    };
    let mut g = pending();
    let e = rdf::append_into(&mut g, &clique, Format::NTriples, &limited).unwrap_err();
    assert!(matches!(e, Error::LimitExceeded { .. }), "{e}");
    let bad = "<urn:a> <urn:p> <urn:c> .\n<urn:a> <urn:p> .";
    let e = rdf::append_into(&mut g, bad, Format::NTriples, &limited).unwrap_err();
    assert_eq!(e.rdf_position().map(|p| p.0), Some(2));
    assert!(g.has_uncommitted_edits());
    assert_eq!(g.commit("").content_digest(), expected);
    // They are part of the next version after a success.
    let mut g = pending();
    append(&mut g, "<urn:a> <urn:p> <urn:c> .", Format::NTriples);
    let s = g.commit("");
    assert!(s.has_edge("urn:a", "urn:b") && s.has_edge("urn:a", "urn:c"));

    // What RDF does not see stays as it is, beside new triples of the same nodes.
    let mut g = pending();
    g.add_node("urn:alone").unwrap();
    g.set_node_attr("urn:b", "level", 1).unwrap();
    append(&mut g, "<urn:b> <urn:p> _:x .", Format::NTriples);
    let s = g.commit("");
    assert!(s.has_node("urn:alone"));
    assert_eq!(
        s.node_attrs("urn:b").unwrap().get("level"),
        Some(&Value::Int(1))
    );
    assert_eq!(s.neighbors("urn:b").unwrap().len(), 1);
    let mut simple = Graph::directed();
    let e = rdf::append_into(&mut simple, "", Format::NTriples, &ParseOptions::default());
    assert_eq!(e, Err(Error::RequiresMultigraph));
    let mut undirected = Graph::new_multi(false);
    let e = rdf::append_into(
        &mut undirected,
        "",
        Format::NTriples,
        &ParseOptions::default(),
    );
    assert_eq!(e, Err(Error::RequiresDirected));
}

#[test]
fn syntax_errors_carry_line_column_and_offset() {
    let cases: [(&str, Format, (usize, usize)); 8] = [
        (
            "<http://a> <http://b> <http://c> .\n<http://a> <http://b> \"x .\n",
            Format::NTriples,
            (2, 27),
        ),
        (
            "<http://a> <http://b> <relative> .\n",
            Format::NTriples,
            (1, 23),
        ),
        (
            "<http://a> <http://b> <http://c> <http://g> .\n",
            Format::NTriples,
            (1, 34),
        ),
        (
            "PREFIX : <http://ex/>\n:a :b :c ;\n  :d \"é\"@1x .\n",
            Format::Turtle,
            (3, 9),
        ),
        (
            "PREFIX : <http://ex/>\n:a :b nope:c .\n",
            Format::Turtle,
            (2, 7),
        ),
        ("<a> <b> <c> .", Format::Turtle, (1, 1)),
        (
            "PREFIX : <http://ex/>\n:g { :a :b :c . ",
            Format::TriG,
            (2, 17),
        ),
        (
            "<http://a> <http://b> \"\\uD800\" .",
            Format::NQuads,
            (1, 24),
        ),
    ];
    for (doc, format, (line, column)) in cases {
        match rdf::parse_dataset(doc, format, None) {
            Err(Error::RdfSyntax {
                line: l,
                column: c,
                offset,
                message,
            }) => {
                assert_eq!((l, c), (line, column), "{doc:?}: {message}");
                assert!(offset <= doc.len());
            }
            other => panic!("{doc:?}: {other:?}"),
        }
    }
    let e = rdf::decode(b"<http://a> <http://b> \"\xc3\x28\" .").unwrap_err();
    assert_eq!(e.rdf_position(), Some((1, 24, 23)));
}

#[test]
fn wide_spaces_are_syntax_errors() {
    for space in ['\u{85}', '\u{a0}', '\u{1680}', '\u{2028}', '\u{3000}'] {
        for format in [
            Format::NTriples,
            Format::NQuads,
            Format::Turtle,
            Format::TriG,
        ] {
            for (before, after) in [
                ("", "<a:s> <a:p> <a:o> ."),
                ("<a:s> ", "<a:p> <a:o> ."),
                ("<a:s> <a:p> ", "<a:o> ."),
                ("<a:s> <a:p> <a:o>", "."),
                ("<a:s> <a:p> <<(", " <a:s> <a:p> <a:o> )>> ."),
            ] {
                let doc = format!("{before}{space}{after}");
                let e = rdf::parse_dataset(&doc, format, None).unwrap_err();
                let column = before.chars().count() + 1;
                assert_eq!(
                    e.rdf_position(),
                    Some((1, column, before.len())),
                    "{doc:?}: {e}"
                );
                let found = format!("{:?}", space).replace('\'', "");
                assert!(e.to_string().contains(&found), "{doc:?}: {e}");
            }
        }
        assert!(Term::from_node_id(&format!("<<({space}")).is_err());
    }
}

#[test]
fn nesting_is_bounded_without_recursion_trouble() {
    let deep = rdf::MAX_NESTING + 1;
    let doc = format!(
        "PREFIX : <http://ex/>\n:a :p {}:b{} .",
        "[ :q ".repeat(deep),
        " ]".repeat(deep)
    );
    let e = rdf::parse_dataset(&doc, Format::Turtle, None).unwrap_err();
    assert!(e.to_string().contains("nesting"), "{e}");
    let doc = format!(
        "<http://a> <http://b> {}<http://c>{} .",
        "<<( <http://s> <http://p> ".repeat(deep),
        " )>>".repeat(deep)
    );
    assert!(rdf::parse_dataset(&doc, Format::NTriples, None).is_err());
    // A long collection is not nesting: it parses, maps and writes back.
    let items: Vec<String> = (0..20_000).map(|i| format!("\"{i}\"")).collect();
    let doc = format!("PREFIX : <http://ex/>\n:a :list ( {} ) .", items.join(" "));
    let s = parse(&doc, Format::Turtle);
    assert_eq!(s.edge_count(), 1 + 2 * 20_000);
    let text = rdf::serialize(&s, Format::Turtle, &Prefixes::new()).unwrap();
    assert_eq!(
        parse(&text, Format::Turtle).content_digest(),
        s.content_digest()
    );
    // So is a long chain of nested blank nodes, which the writer labels beyond its depth.
    let doc = format!(
        "PREFIX : <http://ex/>\n:a :next _:n0 .\n{}",
        (0..5000)
            .map(|i| format!("_:n{i} :next _:n{} ; :v {i} .\n", i + 1))
            .collect::<String>()
    );
    let s = parse(&doc, Format::Turtle);
    assert_round_trips(&s);
}

/// A triple term of `levels` levels in N-Triples (0: an IRI).
fn nested_term(levels: usize) -> String {
    format!(
        "{}<http://ex/o>{}",
        "<<( <http://ex/s> <http://ex/p> ".repeat(levels),
        " )>>".repeat(levels)
    )
}

#[test]
fn everything_written_at_the_nesting_limit_can_be_read() {
    let rdf_ns = |local: &str| format!("<http://www.w3.org/1999/02/22-rdf-syntax-ns#{local}>");
    let mut documents = 0;
    for levels in [1, 32, 62, 63, 64] {
        for brackets in [0, 1, 2, 31, 32, 33] {
            // The blank nodes on the way to the triple term: property lists, lists, or both.
            for lists in [[false, false], [true, true], [false, true]] {
                for start in ["<http://ex/a>", "_:free", "_:annotation"] {
                    let named = documents % 2 == 1;
                    let graph = if named { " <http://ex/g>" } else { "" };
                    let mut doc = String::new();
                    let mut add = |s: &str, p: &str, o: &str| {
                        doc.push_str(&format!("{s} {p} {o}{graph} .\n"));
                    };
                    if start == "_:annotation" {
                        add("<http://ex/a>", "<http://ex/b>", "<http://ex/c>");
                        let triple = "<<( <http://ex/a> <http://ex/b> <http://ex/c> )>>";
                        add(start, &rdf_ns("reifies"), triple);
                    }
                    let (mut node, mut is_list) = (start.to_string(), false);
                    for i in 0..=brackets {
                        let object = if i < brackets {
                            format!("_:n{i}")
                        } else {
                            nested_term(levels)
                        };
                        if is_list {
                            // ( "i" object )
                            let cell = format!("_:c{i}");
                            add(&node, &rdf_ns("first"), &format!("\"{i}\""));
                            add(&node, &rdf_ns("rest"), &cell);
                            add(&cell, &rdf_ns("first"), &object);
                            add(&cell, &rdf_ns("rest"), &rdf_ns("nil"));
                        } else {
                            add(&node, "<http://ex/n>", &format!("\"{i}\""));
                            add(&node, "<http://ex/q>", &object);
                        }
                        (node, is_list) = (object, lists[i % 2]);
                    }
                    let format = if named { Format::TriG } else { Format::Turtle };
                    let s = parse(&doc, Format::NQuads);
                    let text = rdf::serialize(&s, format, &Prefixes::new()).unwrap();
                    assert_eq!(
                        parse(&text, format).content_digest(),
                        s.content_digest(),
                        "{text}"
                    );
                    documents += 1;
                }
            }
        }
    }
    assert_eq!(documents, 5 * 6 * 3 * 3);
    // A blank node keeps its brackets as long as they fit.
    let turtle = |levels: usize| {
        let s = parse(
            &format!("_:x <http://ex/p> {} .", nested_term(levels)),
            Format::NTriples,
        );
        rdf::serialize(&s, Format::Turtle, &Prefixes::new()).unwrap()
    };
    assert!(turtle(63).contains("\n[\n    <http://ex/p> <<( "));
    assert!(turtle(64).contains("\n_:b") && !turtle(64).contains('['));
}

#[test]
fn annotations_count_the_level_of_their_triple_term() {
    // A reifier relates to `<<( s p o )>>`, which has one level more than `o`.
    for note in [
        "{| <http://ex/q> 1 |}",
        "~",
        "~ <http://ex/r> {| <http://ex/q> 1 |}",
    ] {
        let doc = |levels: usize| {
            format!(
                "<http://ex/a>\n<http://ex/b> {}\n  {note} .",
                nested_term(levels)
            )
        };
        assert_round_trips(&parse(&doc(63), Format::Turtle));
        let e = rdf::parse_dataset(&doc(64), Format::Turtle, None).unwrap_err();
        assert!(
            e.to_string().contains("nesting deeper than 64 levels"),
            "{e}"
        );
        assert_eq!(e.rdf_position().map(|p| (p.0, p.1)), Some((3, 3)), "{note}");
    }
    // An annotated edge of the graph API is refused instead of written so that nothing reads it.
    let annotated = |levels: usize| {
        let object = nested_term(levels);
        let mut g = multigraph();
        g.add_nodes([ex("a"), object.clone()]).unwrap();
        g.add_parallel_edge(
            &ex("a"),
            &object,
            Some(&ex("p")),
            1,
            [("k", Value::from("v"))],
        )
        .unwrap();
        g.commit("")
    };
    assert_round_trips(&annotated(63));
    let s = annotated(64);
    for f in [Format::NQuads, Format::Turtle] {
        let e = rdf::serialize(&s, f, &Prefixes::new()).unwrap_err();
        assert!(
            e.to_string()
                .contains("nests 64 levels deep cannot have an annotation"),
            "{e}"
        );
    }
}

#[test]
fn poison_datasets_stop_at_the_work_limit() {
    // A clique of blank nodes: RDFC-1.0 explores permutations of every neighbourhood, so the
    // default limit stops it.
    let clique = |n: usize| {
        let mut doc = String::new();
        for i in 0..n {
            for j in 0..n {
                if i != j {
                    doc.push_str(&format!("_:e{i} <http://ex/p> _:e{j} .\n"));
                }
            }
        }
        doc
    };
    let e = rdf::parse(&clique(10), Format::NQuads, &ParseOptions::default(), "").unwrap_err();
    assert!(matches!(e, Error::LimitExceeded(_)), "{e}");
    assert!(e.to_string().contains("raise the work limit"));
    // A smaller clique fits the default limit, and an explicit limit is honoured both ways.
    let d = rdf::parse_dataset(&clique(6), Format::NQuads, None).unwrap();
    let c = d.canonicalize(&CanonicalOptions::default()).unwrap();
    assert!(
        c.work() > 1_000 && c.work() <= rdf::default_work_limit(6),
        "{}",
        c.work()
    );
    let tight = CanonicalOptions {
        work_limit: Some(1_000),
        ..CanonicalOptions::default()
    };
    assert!(matches!(
        d.canonicalize(&tight),
        Err(Error::LimitExceeded(_))
    ));
    // A chain of indistinguishable blank nodes needs quadratic work: a short one fits the
    // default limit, a long one stops at the limit without deep recursion.
    let chain = |n: usize| -> String {
        (0..n)
            .map(|i| format!("_:c{i} <http://ex/p> _:c{} .\n", i + 1))
            .collect()
    };
    assert!(rdf::parse(&chain(100), Format::NTriples, &ParseOptions::default(), "").is_ok());
    let limited = ParseOptions {
        work_limit: Some(100_000),
        ..ParseOptions::default()
    };
    let e = rdf::parse(&chain(3000), Format::NTriples, &limited, "").unwrap_err();
    assert!(matches!(e, Error::LimitExceeded(_)), "{e}");
    let small = "_:a <http://ex/p> _:b .\n_:b <http://ex/p> _:a .\n";
    let tight = ParseOptions {
        work_limit: Some(1),
        ..ParseOptions::default()
    };
    assert!(rdf::parse(small, Format::NTriples, &tight, "").is_err());
    assert!(rdf::parse(small, Format::NTriples, &ParseOptions::default(), "").is_ok());
}

#[test]
fn node_ids_decode_to_terms() {
    let s = ttl(r#":a :p "x\"y"^^:dt , "v"@en-gb--ltr , <<( :a :p _:b )>> , _:b ."#);
    let view = RdfView::new(&s).unwrap();
    let mut kinds = BTreeMap::new();
    for q in view.quads_with_subject(&ex("a")) {
        let kind = match TermRef::parse(q.object()).unwrap() {
            TermRef::Iri(_) => "iri",
            TermRef::BlankNode(_) => "blank",
            TermRef::Literal(l) => {
                if l.language.is_some() {
                    assert_eq!(l.direction, Some(BaseDirection::Ltr));
                    assert_eq!(l.language, Some("en-gb"));
                    "lang"
                } else {
                    assert_eq!(l.lexical, "x\"y");
                    "typed"
                }
            }
            TermRef::Triple(t) => {
                let term = Term::from_node_id(t).unwrap();
                assert!(matches!(term, Term::Triple(_)));
                "triple"
            }
        };
        *kinds.entry(kind).or_insert(0) += 1;
    }
    assert_eq!(kinds.len(), 4);
    let (subject, predicate, _) = view.quads()[0].terms().unwrap();
    assert!(subject.is_resource());
    assert!(matches!(predicate, Term::Iri(_)));
}

#[test]
fn a_view_contains_the_quads_that_it_lists() {
    // A view shows the edges that are no triples as well. The key of a quad in a named graph is not that of
    // one in the default graph whose predicate has a space.
    let keys = ["urn:p", "urn:p urn:g", "urn:p ", "\"x\"", "", " ", "a b c"];
    let predicates = [
        "urn:p",
        "\"x\"",
        "",
        "urn:p urn:g",
        "urn:p ",
        " ",
        "a",
        "a b",
        "a b c",
    ];
    let graphs = [None, Some("urn:g"), Some(""), Some("b c"), Some("c")];
    for key in keys {
        let mut g = multigraph();
        g.add_nodes(["urn:a", "urn:b"]).unwrap();
        g.add_parallel_edge("urn:a", "urn:b", Some(key), 1, [("by", Value::from("me"))])
            .unwrap();
        let view = RdfView::new(&g.commit("")).unwrap();
        let quads = view.quads();
        let mut found = 0;
        for (p, graph) in predicates.iter().flat_map(|p| graphs.map(|g| (*p, g))) {
            let listed = quads
                .iter()
                .any(|q| (q.predicate(), q.graph()) == (p, graph));
            let quad = ["urn:a", p, "urn:b"];
            assert_eq!(
                view.contains(quad[0], p, quad[2], graph),
                listed,
                "{key:?} {p:?} {graph:?}"
            );
            let attrs = view.annotations(quad[0], p, quad[2], graph);
            assert_eq!(
                attrs.is_some_and(|a| a.len() == 1),
                listed,
                "{key:?} {p:?} {graph:?}"
            );
            found += usize::from(listed);
        }
        assert_eq!(found, 1, "{key:?}");
    }
}

// ---------------------------------------------------------------- property tests

fn config(default_seed: u64) -> Config {
    let cases = std::env::var("CHRONOGRAPH_PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(96);
    let seed = std::env::var("CHRONOGRAPH_PROPTEST_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_seed);
    Config {
        cases,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        ..Config::default()
    }
}

fn iri_term() -> impl Strategy<Value = Term> {
    prop::sample::select(vec![
        "http://ex.org/a",
        "http://ex.org/b",
        "http://ex.org/c",
        "urn:x:é",
        "http://ex.org/a%20b",
        "https://yoichiozaki.github.io/chronograph/attr#k",
    ])
    .prop_map(|s| Term::iri(s).unwrap())
}

fn blank_term() -> impl Strategy<Value = Term> {
    (0..5u8).prop_map(|i| Term::blank(&format!("b{i}")).unwrap())
}

fn literal() -> impl Strategy<Value = Literal> {
    let text = prop::collection::vec(
        prop::sample::select(vec![
            'a', 'z', ' ', '"', '\\', '\n', '\r', '\t', '\u{0}', '\u{7f}', 'é', '😀', '\u{FFFE}',
            '\u{2028}',
        ]),
        0..6,
    )
    .prop_map(|cs| cs.into_iter().collect::<String>());
    prop_oneof![
        text.clone().prop_map(|s| Literal::string(&s)),
        (
            text.clone(),
            prop::sample::select(vec!["en", "EN-us", "ja", "de-CH-1901"])
        )
            .prop_map(|(s, l)| Literal::lang(&s, l).unwrap()),
        (text, prop::sample::select(vec!["ar", "he"]), any::<bool>()).prop_map(|(s, l, d)| {
            Literal::dir_lang(
                &s,
                l,
                if d {
                    BaseDirection::Ltr
                } else {
                    BaseDirection::Rtl
                },
            )
            .unwrap()
        }),
        prop::sample::select(vec![
            ("0", xsd::INTEGER),
            ("-17", xsd::INTEGER),
            ("+5", xsd::INTEGER),
            ("12345678901234567890123", xsd::INTEGER),
            ("1.50", xsd::DECIMAL),
            ("1.0E0", xsd::DOUBLE),
            ("-0.0E0", xsd::DOUBLE),
            ("NaN", xsd::DOUBLE),
            ("2e3", xsd::DOUBLE),
            ("true", xsd::BOOLEAN),
            ("0", xsd::BOOLEAN),
            ("2024-02-29", xsd::DATE),
            ("x", "http://ex.org/dt"),
        ])
        .prop_map(|(lex, dt)| Literal::typed(lex, dt).unwrap()),
    ]
}

fn object(depth: u32) -> BoxedStrategy<Term> {
    let leaf = prop_oneof![iri_term(), blank_term(), literal().prop_map(Term::from)];
    if depth == 0 {
        return leaf.boxed();
    }
    prop_oneof![
        3 => leaf,
        1 => (prop_oneof![iri_term(), blank_term()], iri_term(), object(depth - 1)).prop_map(
            |(s, p, o)| Term::from(Triple::new(s, Iri::new(p.as_iri().unwrap()).unwrap(), o).unwrap())
        ),
    ]
    .boxed()
}

/// A random dataset: triples in the default graph and in named graphs, with some annotations
/// (blank reifiers with literal values in the attribute namespace) of earlier triples.
fn dataset() -> impl Strategy<Value = Dataset> {
    let quad = (
        prop_oneof![iri_term(), blank_term()],
        iri_term(),
        object(2),
        prop::option::weighted(0.3, prop_oneof![iri_term(), blank_term()]),
    );
    (
        prop::collection::vec(quad, 1..14),
        prop::collection::vec(
            (any::<prop::sample::Index>(), literal(), 0..3u8, 0..3u8),
            0..4,
        ),
    )
        .prop_map(|(quads, notes)| {
            let mut out: Vec<Quad> = quads
                .into_iter()
                .map(|(s, p, o, g)| {
                    Quad::new(s, Iri::new(p.as_iri().unwrap()).unwrap(), o, g).unwrap()
                })
                .collect();
            let asserted = out.clone();
            for (n, (at, value, key, reifier)) in notes.into_iter().enumerate() {
                let q = at.get(&asserted);
                let r = Term::blank(&format!("r{n}x{reifier}")).unwrap();
                let t = Triple::new(
                    q.subject().clone(),
                    q.predicate().clone(),
                    q.object().clone(),
                )
                .unwrap();
                let reifies = Iri::new(RDF_REIFIES).unwrap();
                out.push(Quad::new(r.clone(), reifies, t.into(), q.graph().cloned()).unwrap());
                let p = Iri::new(&format!("{ATTRIBUTE_NAMESPACE}k{key}")).unwrap();
                out.push(Quad::new(r, p, value.into(), q.graph().cloned()).unwrap());
            }
            Dataset::from_quads(out)
        })
}

/// The quads with `name(label)` for every blank node label.
fn with_labels(quads: &[Quad], name: &dyn Fn(&str) -> String) -> Vec<Quad> {
    fn term(t: &Term, name: &dyn Fn(&str) -> String) -> Term {
        match t {
            Term::BlankNode(b) => Term::blank(&name(b.label())).unwrap(),
            Term::Triple(tr) => Term::from(
                Triple::new(
                    term(tr.subject(), name),
                    tr.predicate().clone(),
                    term(tr.object(), name),
                )
                .unwrap(),
            ),
            other => other.clone(),
        }
    }
    quads
        .iter()
        .map(|q| {
            Quad::new(
                term(q.subject(), name),
                q.predicate().clone(),
                term(q.object(), name),
                q.graph().map(|g| term(g, name)),
            )
            .unwrap()
        })
        .collect()
}

fn relabelled(d: &Dataset, salt: u64) -> Dataset {
    let mut quads = with_labels(d.quads(), &|label| format!("q{salt}_{label}"));
    quads.reverse();
    Dataset::from_quads(quads)
}

fn check_dataset(d: &Dataset) -> Result<(), String> {
    let base = rdf::write(d, Format::NQuads, &Prefixes::new()).map_err(|e| e.to_string())?;
    let s = rdf::parse(&base, Format::NQuads, &ParseOptions::default(), "")
        .map_err(|e| format!("{e}\n{base}"))?;
    let held = rdf::to_dataset(&s).map_err(|e| e.to_string())?;
    if !iso(&held, d) {
        return Err(format!(
            "snapshot holds\n{}\ninstead of\n{base}",
            held.to_nquads()
        ));
    }
    for f in [Format::NQuads, Format::TriG] {
        let text = rdf::serialize(&s, f, &Prefixes::new()).map_err(|e| e.to_string())?;
        let back = rdf::parse(&text, f, &ParseOptions::default(), "")
            .map_err(|e| format!("{f:?}: {e}\n{text}"))?;
        if back.content_digest() != s.content_digest() {
            return Err(format!("{f:?} round trip changed the snapshot\n{text}"));
        }
    }
    // The TriG writer on the dataset itself, and a relabelled copy: same snapshot.
    let trig = rdf::write(d, Format::TriG, &Prefixes::common()).map_err(|e| e.to_string())?;
    let from_trig = rdf::parse(&trig, Format::TriG, &ParseOptions::default(), "")
        .map_err(|e| format!("{e}\n{trig}"))?;
    let copy = rdf::write(&relabelled(d, 7), Format::NQuads, &Prefixes::new())
        .map_err(|e| e.to_string())?;
    let from_copy = rdf::parse(&copy, Format::NQuads, &ParseOptions::default(), "")
        .map_err(|e| e.to_string())?;
    for (what, other) in [("TriG", &from_trig), ("relabelled", &from_copy)] {
        if other.content_digest() != s.content_digest() {
            return Err(format!("{what} copy gave another snapshot\n{trig}\n{base}"));
        }
    }
    let has_named = !d.graph_names().is_empty();
    let has_forbidden_xml_char = base.contains("\\u0000") || base.contains("\\uFFFE");
    match rdf::serialize(&s, Format::RdfXml, &Prefixes::new()) {
        Ok(xml) if !has_named && !has_forbidden_xml_char => {
            let from_xml = rdf::parse(&xml, Format::RdfXml, &ParseOptions::default(), "")
                .map_err(|e| format!("RdfXml: {e}\n{xml}"))?;
            if from_xml.content_digest() != s.content_digest() {
                return Err(format!("RdfXml round trip changed the snapshot\n{xml}"));
            }
        }
        Ok(xml) => {
            return Err(format!(
                "RdfXml accepted named graphs or forbidden XML 1.0 chars:\n{base}\n->\n{xml}"
            ));
        }
        Err(Error::InvalidArgument(_)) if has_named || has_forbidden_xml_char => {}
        Err(e) => return Err(format!("unexpected RdfXml error: {e}\n{base}")),
    }
    Ok(())
}

#[test]
fn appending_random_datasets_gives_their_merge() {
    // The labels of the datasets overlap; the expected snapshot is that of the union after
    // giving them different labels by hand.
    let mut runner = TestRunner::new(config(367));
    let three = (dataset(), dataset(), dataset());
    runner
        .run(&three, |(a, b, c)| {
            let sets = [&a, &b, &c];
            let apart = sets
                .iter()
                .zip(["a_", "b_", "c_"])
                .flat_map(|(d, mark)| with_labels(d.quads(), &|label| format!("{mark}{label}")));
            let union = Dataset::from_quads(apart);
            let expected = rdf::from_dataset(&union, None, "").unwrap();
            let merged = a.clone().merge(b.clone()).merge(c.clone());
            prop_assert!(iso(&merged, &union), "{}", merged.to_nquads());
            for order in [[0, 1, 2], [2, 0, 1]] {
                let mut g = multigraph();
                for i in order {
                    append(&mut g, &sets[i].to_nquads(), Format::NQuads);
                }
                let s = g.commit("");
                prop_assert_eq!(s.content_digest(), expected.content_digest());
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn random_datasets_round_trip_through_snapshots_and_every_dataset_format() {
    let mut runner = TestRunner::new(config(20261222));
    runner
        .run(&dataset(), |d| {
            check_dataset(&d).map_err(TestCaseError::fail)
        })
        .unwrap();
}

/// Writes a TriG document from a list of choices, with blank nodes everywhere the grammar
/// allows them: `_:` with the label `{prefix}0` to `{prefix}5`, or without a label.
struct LabelledDocument<'a> {
    choices: std::slice::Iter<'a, u8>,
    prefix: &'a str,
}

impl LabelledDocument<'_> {
    fn below(&mut self, n: u8) -> u8 {
        self.choices.next().unwrap_or(&0) % n
    }

    fn node(&mut self) -> String {
        match self.below(5) {
            0 => "<urn:a>".into(),
            1 | 2 => "[]".into(),
            _ => {
                let n = self.below(6);
                format!("_:{}{n}", self.prefix)
            }
        }
    }

    fn triple_object(&mut self, depth: u8) -> String {
        match self.below(3) {
            0 if depth > 0 => {
                let (s, o) = (self.node(), self.triple_object(depth - 1));
                format!("<<( {s} <urn:p> {o} )>>")
            }
            _ => self.node(),
        }
    }

    fn object(&mut self, depth: u8) -> String {
        match self.below(8) {
            0 if depth > 0 => format!("[ <urn:q> {} ]", self.object(depth - 1)),
            1 if depth > 0 => {
                let (a, b) = (self.object(depth - 1), self.object(depth - 1));
                format!("( {a} {b} )")
            }
            2 => {
                let (s, o) = (self.node(), self.triple_object(1));
                format!("<< {s} <urn:p> {o} >>")
            }
            3 => {
                let (s, o, r) = (self.node(), self.triple_object(1), self.node());
                format!("<< {s} <urn:p> {o} ~ {r} >>")
            }
            _ => self.triple_object(2),
        }
    }

    fn statement(&mut self) -> String {
        let (s, o) = (self.node(), self.object(2));
        let note = match self.below(6) {
            0 => "~".into(),
            1 => format!("~ {}", self.node()),
            2 => format!("{{| <urn:q> {} |}}", self.object(1)),
            3 => format!("~ {} {{| <urn:q> {} |}}", self.node(), self.object(1)),
            _ => String::new(),
        };
        let triple = format!("{s} <urn:p> {o} {note} .");
        match self.below(3) {
            0 => format!("{} {{ {triple} }}", self.node()),
            _ => triple,
        }
    }

    fn write(choices: &[u8], prefix: &str) -> String {
        let choices = choices.iter();
        let mut document = LabelledDocument { choices, prefix };
        let mut lines = Vec::new();
        while document.choices.len() > 0 {
            lines.push(document.statement());
        }
        lines.join("\n")
    }
}

#[test]
fn documents_keep_their_blank_node_labels() {
    let parse = |doc: &str, format: Format| {
        let mut quads = Vec::new();
        rdf::parse_quads(doc, format, None, |q| {
            quads.push(q);
            Ok(())
        })
        .unwrap();
        quads
    };
    // The labels of the subjects, whatever the order of the statements.
    for (doc, labels) in [
        ("[] <urn:p> 1 . _:g0 <urn:q> 2 .", ["g1", "g0"]),
        ("_:g0 <urn:q> 2 . [] <urn:p> 1 .", ["g0", "g1"]),
        ("[] <urn:p> 1 . _:g1 <urn:q> _:g0.", ["g2", "g1"]),
        // Labels that only look like a generated one take no number away.
        ("[] <urn:p> 1 . _:g00 <urn:q> _:g0a .", ["g0", "g00"]),
        (
            "[] <urn:p> 1 . _:g18446744073709551616 <urn:q> _:g .",
            ["g0", "g18446744073709551616"],
        ),
    ] {
        for format in [Format::Turtle, Format::TriG] {
            let quads = parse(doc, format);
            let subjects: Vec<String> = quads.iter().map(|q| q.subject().to_node_id()).collect();
            assert_eq!(subjects, labels.map(|l| format!("_:{l}")), "{doc}");
        }
    }
    // Random documents against the same documents with labels that cannot collide.
    let collisions = std::cell::Cell::new(0);
    let mut runner = TestRunner::new(config(343));
    runner
        .run(&prop::collection::vec(any::<u8>(), 1..60), |choices| {
            let doc = LabelledDocument::write(&choices, "g");
            let free: Vec<String> = (0..500)
                .map(|n| format!("g{n}"))
                .filter(|label| !doc.contains(&format!("_:{label}")))
                .collect();
            if doc.contains("_:g0") && doc.contains("[]") {
                collisions.set(collisions.get() + 1);
            }
            let apart = parse(&LabelledDocument::write(&choices, "x"), Format::TriG);
            let expected = with_labels(&apart, &|label| match label.strip_prefix('x') {
                Some(n) => format!("g{n}"),
                None => free[label[1..].parse::<usize>().unwrap()].clone(),
            });
            prop_assert_eq!(parse(&doc, Format::TriG), expected, "{}", doc);
            Ok(())
        })
        .unwrap();
    assert!(collisions.get() > 20, "{collisions:?}");
}

/// Valid documents to corrupt: W3C inputs of every format and a few generated ones.
fn corpus() -> Vec<(String, Format)> {
    let mut out = Vec::new();
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/w3c/rdf-tests/rdf");
    for (dir, ext, f) in [
        ("rdf11/rdf-turtle", "ttl", Format::Turtle),
        ("rdf12/rdf-turtle/syntax", "ttl", Format::Turtle),
        ("rdf11/rdf-trig", "trig", Format::TriG),
        ("rdf12/rdf-n-triples/syntax", "nt", Format::NTriples),
        ("rdf11/rdf-n-quads", "nq", Format::NQuads),
        ("rdf11/rdf-xml/xmlbase", "rdf", Format::RdfXml),
        ("rdf12/rdf-xml/eval", "rdf", Format::RdfXml),
    ] {
        let mut files: Vec<_> = std::fs::read_dir(root.join(dir))
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == ext))
            .collect();
        files.sort();
        for p in files.iter().step_by(5) {
            if let Ok(text) = String::from_utf8(std::fs::read(p).unwrap()) {
                out.push((text, f));
            }
        }
    }
    out
}

#[test]
fn corrupted_documents_fail_cleanly_with_positions() {
    let corpus = corpus();
    assert!(corpus.len() > 100);
    let pieces = [
        "<",
        ">",
        "<<",
        "<<(",
        ")>>",
        ">>",
        "{|",
        "|}",
        "~",
        "\"",
        "'''",
        "\\u12",
        "@",
        "^^",
        "_:",
        ":",
        ".",
        ";",
        ",",
        "[",
        "]",
        "(",
        ")",
        "{",
        "}",
        "#",
        "\n",
        "\r",
        " ",
        "é",
        "\u{0}",
        "1.",
        "e9",
        "a",
        "PREFIX",
        "GRAPH",
        "<?xml",
        "<!DOCTYPE",
        "<!ENTITY",
        "<![CDATA[",
        "]]>",
        "</",
        "/>",
        "&amp;",
        "&#x",
        "xmlns=",
    ];
    let mut rng = proptest::test_runner::TestRng::from_seed(
        proptest::test_runner::RngAlgorithm::ChaCha,
        &[7; 32],
    );
    let mut errors = 0;
    let mut checked = 0;
    for round in 0..6 {
        for (text, format) in &corpus {
            let mut doc = text.clone();
            for _ in 0..=round % 3 {
                let at = {
                    let mut i = (rng.next_u64() as usize) % (doc.len() + 1);
                    while !doc.is_char_boundary(i) {
                        i -= 1;
                    }
                    i
                };
                match rng.next_u64() % 3 {
                    0 => {
                        let end = (at + 1 + (rng.next_u64() as usize) % 8).min(doc.len());
                        let mut end = end;
                        while !doc.is_char_boundary(end) {
                            end += 1;
                        }
                        doc.replace_range(at..end, "");
                    }
                    1 => doc.insert_str(at, pieces[(rng.next_u64() as usize) % pieces.len()]),
                    _ => doc.truncate(at),
                }
            }
            for f in [*format, Format::Turtle, Format::NQuads, Format::RdfXml] {
                checked += 1;
                let base = Some("http://example.org/base/");
                match rdf::parse_dataset(&doc, f, base) {
                    Ok(d) => {
                        // Whatever parses must also map and write back.
                        let s = rdf::from_dataset(&d, None, "");
                        if let Ok(s) = s {
                            let text =
                                rdf::serialize(&s, Format::NQuads, &Prefixes::new()).unwrap();
                            assert_eq!(
                                parse(&text, Format::NQuads).content_digest(),
                                s.content_digest()
                            );
                        }
                    }
                    Err(Error::RdfSyntax {
                        line,
                        column,
                        offset,
                        ..
                    }) => {
                        errors += 1;
                        assert!(offset <= doc.len());
                        let before = &doc[..offset];
                        let lines = before.matches('\n').count() + before.matches('\r').count()
                            - before.matches("\r\n").count();
                        assert_eq!(line, lines + 1, "{doc:?} at {offset}");
                        assert!(column >= 1);
                    }
                    Err(other) => panic!("unexpected error kind {other:?} for {doc:?}"),
                }
            }
        }
    }
    assert!(errors > checked / 4, "{errors} of {checked}");
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = proptest::test_runner::TestRng::from_seed(
        proptest::test_runner::RngAlgorithm::ChaCha,
        &[11; 32],
    );
    let alphabet = b"<>\"'_:.;,[](){}|~@^#\\ \n\rabcxyzABC0123456789+-eE%/";
    for n in 0..4000 {
        let len = (rng.next_u64() % 60) as usize;
        let bytes: Vec<u8> = (0..len)
            .map(|_| {
                let r = rng.next_u64();
                if r.is_multiple_of(17) {
                    (r >> 8) as u8
                } else {
                    alphabet[(r as usize >> 8) % alphabet.len()]
                }
            })
            .collect();
        let format = [
            Format::NTriples,
            Format::NQuads,
            Format::Turtle,
            Format::TriG,
            Format::RdfXml,
        ][n % 5];
        if format == Format::RdfXml {
            if let Ok(text) = rdf::decode_xml(&bytes) {
                let _ = rdf::parse(
                    &text,
                    format,
                    &ParseOptions {
                        base: Some("http://b/".into()),
                        ..ParseOptions::default()
                    },
                    "",
                );
            }
        } else if let Ok(text) = rdf::decode(&bytes) {
            let _ = rdf::parse(
                text,
                format,
                &ParseOptions {
                    base: Some("http://b/".into()),
                    ..ParseOptions::default()
                },
                "",
            );
        }
    }
}

#[test]
fn rdfxml_constructs_utf16_and_readable_writer() {
    for name in [
        "rdfxml",
        "rdf/xml",
        "rdf-xml",
        "xml",
        "application/rdf+xml",
        "RDF/XML",
    ] {
        assert_eq!(Format::from_name(name), Some(Format::RdfXml), "{name}");
    }
    for ext in ["rdf", "owl", "xml", "OWL"] {
        assert_eq!(Format::from_extension(ext), Some(Format::RdfXml), "{ext}");
    }
    assert_eq!(Format::RdfXml.name(), "rdfxml");
    assert!(!Format::RdfXml.has_datasets());

    let doc = r#"<?xml version="1.0" encoding="utf-8"?>
<!DOCTYPE rdf:RDF [
  <!ENTITY owl "http://www.w3.org/2002/07/owl#">
  <!ENTITY ex "http://example.org/">
]>
<!-- ontology header -->
<?editor chronograph?>
<rdf:RDF
  xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
  xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#"
  xmlns:owl="&owl;"
  xmlns:ex="&ex;"
  xmlns:its="http://www.w3.org/2005/11/its"
  xml:base="http://example.org/ont"
  rdf:version="1.2"
  its:version="2.0">
  <owl:Class rdf:ID="Flu" rdfs:label="Influenza">
    <ex:arabic xml:lang="ar" its:dir="rtl"><![CDATA[إنفلونزا]]></ex:arabic>
    <ex:code rdf:datatype="http://www.w3.org/2001/XMLSchema#integer">42</ex:code>
    <ex:meta rdf:parseType="Resource">
      <ex:note>inline resource</ex:note>
    </ex:meta>
    <ex:parts rdf:parseType="Collection">
      <rdf:Description rdf:about="&ex;part1"/>
      <ex:Part rdf:about="&ex;part2"/>
    </ex:parts>
    <ex:markup rdf:parseType="Literal"><div class="note"><br/></div></ex:markup>
    <ex:causedBy rdf:resource="&ex;virus" rdf:annotationNodeID="ann1"/>
    <ex:claims rdf:parseType="Triple">
      <rdf:Description rdf:about="&ex;virus">
        <ex:family rdf:resource="&ex;orthomyxo"/>
      </rdf:Description>
    </ex:claims>
  </owl:Class>
  <rdf:Description rdf:nodeID="ann1">
    <ex:source>ICD-11</ex:source>
  </rdf:Description>
  <rdf:Seq rdf:about="&ex;seq">
    <rdf:li>first</rdf:li>
    <rdf:li>second</rdf:li>
  </rdf:Seq>
</rdf:RDF>
"#;

    let options = ParseOptions::default();
    let s = rdf::parse(doc, Format::RdfXml, &options, "ont").unwrap();
    let mut prefs = Prefixes::new();
    prefs.insert("ex", EX).unwrap();
    prefs.insert("unused", "http://unused.example/").unwrap();
    let written = rdf::serialize(&s, Format::RdfXml, &prefs).unwrap();
    assert!(
        written.contains("<owl:Class rdf:about=\"http://example.org/ont#Flu\">"),
        "{written}"
    );
    assert!(
        written.contains("rdf:parseType=\"Collection\""),
        "{written}"
    );
    assert!(written.contains("rdf:parseType=\"Resource\""), "{written}");
    assert!(
        written.contains("rdf:parseType=\"Literal\"><div class=\"note\"><br></br></div>"),
        "{written}"
    );
    assert!(written.contains("rdf:parseType=\"Triple\""), "{written}");
    assert!(written.contains("rdf:annotationNodeID="), "{written}");
    assert!(
        !written.contains("xmlns:unused="),
        "unused prefix declared:\n{written}"
    );
    assert_eq!(
        parse(&written, Format::RdfXml).content_digest(),
        s.content_digest()
    );

    // UTF-16LE and UTF-16BE with BOM decode to the identical snapshot.
    for big_endian in [false, true] {
        let decl = if big_endian { "UTF-16BE" } else { "UTF-16LE" };
        let u16_doc = doc.replacen("utf-8", decl, 1);
        let mut raw = if big_endian {
            vec![0xFE, 0xFF]
        } else {
            vec![0xFF, 0xFE]
        };
        for unit in u16_doc.encode_utf16() {
            raw.extend_from_slice(&if big_endian {
                unit.to_be_bytes()
            } else {
                unit.to_le_bytes()
            });
        }
        let decoded = rdf::decode_xml(&raw).unwrap();
        let from_u16 = rdf::parse(&decoded, Format::RdfXml, &options, "").unwrap();
        assert_eq!(from_u16.content_digest(), s.content_digest());
    }

    // What RDF/XML cannot express fails upfront before writing anything.
    for (bad_nt, needle) in [
        (
            "<http://ex/s> <http://ex/> <http://ex/o> .",
            "no XML local name",
        ),
        (
            "<http://ex/s> <http://ex/123> <http://ex/o> .",
            "no XML local name",
        ),
        (
            "<http://ex/s> <http://www.w3.org/1999/02/22-rdf-syntax-ns#Description> <http://ex/o> .",
            "reserved RDF/XML syntax name",
        ),
        (
            "<http://ex/s> <http://www.w3.org/1999/02/22-rdf-syntax-ns#li> <http://ex/o> .",
            "reserved RDF/XML syntax name",
        ),
        (
            "<http://ex/s> <http://ex/p> \"a\\u0000b\" .",
            "XML 1.0 forbids",
        ),
    ] {
        let bad_snap = parse(bad_nt, Format::NTriples);
        let err = rdf::serialize(&bad_snap, Format::RdfXml, &Prefixes::new()).unwrap_err();
        assert!(err.to_string().contains(needle), "{needle:?} not in {err}");
    }
}

#[test]
fn rdfxml_hostile_inputs_fail_or_finish_in_linear_time() {
    // Deep XML nesting stops without stack recursion, both outside and inside XML literals.
    let deep_nodes = format!(
        "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:ex=\"http://ex/\">{}{}</rdf:RDF>",
        "<rdf:Description><ex:p>".repeat(150),
        "</ex:p></rdf:Description>".repeat(150)
    );
    let e = rdf::parse_dataset(&deep_nodes, Format::RdfXml, None).unwrap_err();
    assert!(matches!(e, Error::RdfSyntax { .. }), "{e}");

    let deep_lit = format!(
        "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:ex=\"http://ex/\">\
         <rdf:Description rdf:about=\"http://ex/s\"><ex:p rdf:parseType=\"Literal\">{}{}</ex:p></rdf:Description></rdf:RDF>",
        "<a>".repeat(300),
        "</a>".repeat(300)
    );
    assert!(matches!(
        rdf::parse_dataset(&deep_lit, Format::RdfXml, None),
        Err(Error::RdfSyntax { .. })
    ));

    // Broken UTF-8, odd-length UTF-16, unpaired surrogates, UTF-16 without BOM, external entities.
    for bad_bytes in [
        &b"<rdf:RDF>\xff</rdf:RDF>"[..],
        &b"\xff\xfe<\x00r"[..],
        &b"\xff\xfe\x00\xd8<\x00"[..],
        &b"\xfe\xff\xdc\x00\x00<"[..],
        &b"<\x00?\x00x\x00m\x00l\x00"[..],
        &b"\x00\x00\xfe\xff"[..],
    ] {
        assert!(matches!(
            rdf::decode_xml(bad_bytes),
            Err(Error::RdfSyntax { .. })
        ));
    }
    let ext_ent = r#"<!DOCTYPE rdf:RDF [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]>
        <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:ex="http://ex/">
          <rdf:Description rdf:about="http://ex/s"><ex:p>&xxe;</ex:p></rdf:Description>
        </rdf:RDF>"#;
    assert!(matches!(
        rdf::parse_dataset(ext_ent, Format::RdfXml, None),
        Err(Error::RdfSyntax { .. })
    ));

    // Linear-time behavior on long attribute values, many namespaces, and many entities.
    let long_val = "x".repeat(250_000);
    let long_attr_doc = format!(
        "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:ex=\"http://ex/\">\
         <rdf:Description rdf:about=\"http://ex/s\" ex:val=\"{long_val}\"/></rdf:RDF>"
    );
    assert_eq!(
        rdf::parse_dataset(&long_attr_doc, Format::RdfXml, None)
            .unwrap()
            .len(),
        1
    );

    let ns_decls: String = (0..1_500)
        .map(|i| format!(" xmlns:p{i}=\"http://ex/ns{i}#\""))
        .collect();
    let ns_attrs: String = (0..1_500).map(|i| format!(" p{i}:a=\"{i}\"")).collect();
    let many_ns_doc = format!(
        "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"{ns_decls}>\
         <rdf:Description rdf:about=\"http://ex/s\"{ns_attrs}/></rdf:RDF>"
    );
    assert_eq!(
        rdf::parse_dataset(&many_ns_doc, Format::RdfXml, None)
            .unwrap()
            .len(),
        1_500
    );

    let ent_decls: String = (0..1_500)
        .map(|i| format!("<!ENTITY e{i} \"http://ex/item{i}\">\n"))
        .collect();
    let ent_uses: String = (0..1_500)
        .map(|i| format!("<ex:p rdf:resource=\"&e{i};\"/>"))
        .collect();
    let many_ent_doc = format!(
        "<!DOCTYPE rdf:RDF [\n{ent_decls}]>\n\
         <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:ex=\"http://ex/\">\
         <rdf:Description rdf:about=\"http://ex/s\">{ent_uses}</rdf:Description></rdf:RDF>"
    );
    assert_eq!(
        rdf::parse_dataset(&many_ent_doc, Format::RdfXml, None)
            .unwrap()
            .len(),
        1_500
    );
}

#[test]
fn declared_prefixes_are_those_that_the_parser_resolves() {
    let found = |text: &str, format| -> Vec<(String, String)> {
        let found = rdf::declared_prefixes(text, format, Some("http://b/x")).unwrap();
        found.iter().map(|(p, n)| (p.into(), n.into())).collect()
    };
    let pairs = |expected: &[(&str, &str)]| -> Vec<(String, String)> {
        expected
            .iter()
            .map(|&(p, n)| (p.into(), n.into()))
            .collect()
    };
    let turtle = "@base <http://e/zoo> . @prefix : <#> . # @prefix no: <http://no/> .\n\
                  PREFIX p: <q/> :s p:o \"@prefix no: <http://no/> .\" . @prefix : <http://later/> .";
    let expected = pairs(&[("", "http://e/zoo#"), ("p", "http://e/q/")]);
    assert_eq!(found(turtle, Format::Turtle), expected);
    assert_eq!(found(turtle, Format::TriG), expected);
    assert_eq!(
        found("@prefix r: <#> .", Format::Turtle),
        pairs(&[("r", "http://b/x#")])
    );
    let xml = "<!DOCTYPE r [<!ENTITY e \"http://e/\">]><!-- xmlns:no=\"http://no/\" -->\
               <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns=\"&e;zoo#\" \
               xmlns:_x=\"http://no/\"/>";
    assert_eq!(
        found(xml, Format::RdfXml),
        pairs(&[
            ("", "http://e/zoo#"),
            ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#")
        ])
    );
    let json = r#"{"@context": {"e": "http://e/", "z": "e:zoo#", "name": "e:name"}, "e:p": 1}"#;
    assert_eq!(
        found(json, Format::JsonLd),
        pairs(&[("e", "http://e/"), ("z", "http://e/zoo#")])
    );
    let mut options = rdf::jsonld::Options {
        expand_context: Some(r#"{"i": "http://initial/"}"#.into()),
        ..Default::default()
    };
    let remote = r#"{"@context": "http://c/zoo", "z:p": 1}"#;
    assert!(options.declared_prefixes(remote, None).is_err());
    let context = r#"{"@context": {"z": "http://e/zoo#", "name": "z:name"}}"#;
    options
        .contexts
        .insert("http://c/zoo".into(), context.into());
    assert!(
        (options.declared_prefixes(remote, None).unwrap().iter())
            .eq([("i", "http://initial/"), ("z", "http://e/zoo#")])
    );
    assert!(rdf::declared_prefixes("@prefix", Format::Turtle, None).is_err());
}

/// A document fills an empty workspace in one pass, also one for which statements have made indexes by then.
#[test]
fn a_document_fills_a_workspace_that_has_indexes() {
    use chronograph_core::execute;
    let text = "<urn:a> <urn:p> <urn:b> .";
    let none = std::collections::BTreeMap::new();
    let options = ParseOptions::default();
    let expected = rdf::parse(text, Format::NTriples, &options, "").unwrap();
    for statement in [
        "MATCH (a:City) RETURN a",
        "MATCH (a {x: 1}) RETURN a",
        "MATCH (a)-[:T]->(b) RETURN a",
        "CREATE (a:City {x: 1}) WITH a DETACH DELETE a",
    ] {
        let mut g = Graph::new_multi(true);
        execute(&mut g, statement, &none).unwrap();
        rdf::load_into(&mut g, text, Format::NTriples, &options).unwrap();
        assert_eq!(g.commit("").content_digest(), expected.content_digest());
        g.set_node_attr("urn:a", "label", "City").unwrap();
        let found = execute(&mut g, "MATCH (a:City) RETURN a", &none).unwrap();
        assert_eq!(found.rows.len(), 1, "{statement}");
    }
}

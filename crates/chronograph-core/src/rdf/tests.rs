//! Unit tests of the RDF module, including the named tests of the mutation controls.

use super::*;

fn snap(doc: &str, format: Format) -> Snapshot {
    parse(doc, format, &ParseOptions::default(), "").unwrap()
}

#[test]
fn borrowed_literals_preserve_their_datatype() {
    let mut view = LiteralRef {
        lexical: "x".into(),
        datatype: xsd::INTEGER,
        language: Some("en"),
        direction: None,
    };
    assert!(Literal::from_ref(&view).is_err());
    view.language = Some("EN");
    assert!(Literal::from_ref(&view).is_err());
    view.datatype = RDF_LANG_STRING;
    assert_eq!(Literal::from_ref(&view), Literal::lang("x", "en"));
    let check = |r: &LiteralRef<'_>| {
        let t = Term::from(Literal::from_ref(r).unwrap());
        assert_eq!(Term::from_node_id(&t.to_node_id()), Ok(t));
    };
    check(&view);
    view.direction = Some(BaseDirection::Rtl);
    assert!(Literal::from_ref(&view).is_err());
    view.datatype = RDF_DIR_LANG_STRING;
    check(&view);
    view.language = None;
    assert!(Literal::from_ref(&view).is_err());
    view.direction = None;
    assert!(Literal::from_ref(&view).is_err());
    view.datatype = xsd::INTEGER;
    check(&view);
}

#[test]
fn assertions_must_fit_when_converted_to_terms() {
    use crate::sparql::{self, QueryOptions};

    for depth in [MAX_NESTING - 1, MAX_NESTING] {
        let object = "<<( <urn:a> <urn:p> ".repeat(depth) + "<urn:x>" + &" )>>".repeat(depth);
        let s = snap(&format!("<urn:s> <urn:p> {object} ."), Format::NTriples);
        for query in ["CONSTRUCT WHERE { ?s ?p ?o }", "DESCRIBE <urn:s>"] {
            let result = sparql::query(&s, query, &QueryOptions::default()).unwrap();
            let triples = result.triples().unwrap();
            assert_eq!(triples.len(), 1);
            assert_eq!(triples[0].object().to_ntriples(), object);
            let term = Term::try_from(triples[0].clone());
            assert_eq!(term.is_ok(), depth < MAX_NESTING);
            match term {
                Ok(t) => assert_eq!(Term::from_node_id(&t.to_node_id()), Ok(t)),
                Err(e) => assert!(matches!(e, Error::InvalidArgument(_))),
            }
        }
    }
}

#[test]
fn view_reads_records_without_sorting_nodes_or_searching_each_neighbor() {
    use crate::graph::work::{ATTRIBUTE_MAPS_COMPARED, SORTED_NODE_LISTS, take};

    let mut g = snap("<urn:s> <urn:p> <urn:o> .", Format::NTriples).branch();
    g.add_nodes((0..256).map(|i| format!("urn:n{i}"))).unwrap();
    let view = RdfView::new(&g.commit("")).unwrap();
    take(&SORTED_NODE_LISTS);
    assert_eq!(view.quads_with_predicate("urn:p").len(), 1);
    let sorted = take(&SORTED_NODE_LISTS);

    for i in 0..128 {
        for key in ["urn:p", "urn:q"] {
            g.add_parallel_edge(
                "urn:s",
                &format!("urn:n{i}"),
                Some(key),
                1,
                None::<(&str, crate::Value)>,
            )
            .unwrap();
        }
    }
    let view = RdfView::new(&g.commit("")).unwrap();
    take(&ATTRIBUTE_MAPS_COMPARED);
    let quads = view.quads_with_subject("urn:s");
    assert_eq!(quads.len(), 257);
    assert_eq!((sorted, take(&ATTRIBUTE_MAPS_COMPARED)), (0, 0));
    assert!(
        quads
            .windows(2)
            .all(|w| (w[0].object(), w[0].predicate()) < (w[1].object(), w[1].predicate()))
    );
}

#[test]
fn unrelated_blank_nodes_cost_only_the_two_calls() {
    for doc in [
        "_:a <urn:p> <urn:o> .\n_:b <urn:p> <urn:o> .",
        "_:a <urn:p> _:a .\n_:b <urn:p> _:b .",
    ] {
        let d = parse_dataset(doc, Format::NTriples, None).unwrap();
        let run = |limit| {
            d.canonicalize(&CanonicalOptions {
                work_limit: Some(limit),
                ..CanonicalOptions::default()
            })
        };
        assert!(matches!(run(1), Err(Error::LimitExceeded(_))));
        assert_eq!(run(2).unwrap().work(), 2);
    }
}

/// A small deterministic generator (xorshift64*) for the randomized tests.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) % n
    }
}

#[test]
fn canonical_forms_do_not_depend_on_blank_node_labels() {
    // In a 2-regular directed graph of blank nodes (two random permutations, no loops or
    // parallel arcs) every node has the same first-degree hash and two candidates in each
    // neighbourhood, so Hash N-Degree Quads must choose between permutations; relabelling the
    // nodes must not change the result.
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let options = CanonicalOptions::default();
    let mut cases = 0;
    while cases < 60 {
        let n = 5 + rng.below(4) as usize;
        let mut shuffled = || {
            let mut p: Vec<usize> = (0..n).collect();
            for i in (1..n).rev() {
                p.swap(i, rng.below(i as u64 + 1) as usize);
            }
            p
        };
        let (f, g) = (shuffled(), shuffled());
        if (0..n).any(|i| f[i] == i || g[i] == i || f[i] == g[i]) {
            continue;
        }
        cases += 1;
        let names = shuffled();
        let edges: Vec<(usize, usize)> = (0..n).flat_map(|i| [(i, f[i]), (i, g[i])]).collect();
        let doc = |name: &dyn Fn(usize) -> String| -> String {
            edges
                .iter()
                .map(|&(u, v)| format!("{} <http://ex/p> {} .\n", name(u), name(v)))
                .collect()
        };
        let a = parse_dataset(&doc(&|i| format!("_:n{i}")), Format::NQuads, None).unwrap();
        let b = parse_dataset(&doc(&|i| format!("_:m{}", names[i])), Format::NQuads, None).unwrap();
        assert_eq!(
            a.canonicalize(&options).unwrap().nquads(),
            b.canonicalize(&options).unwrap().nquads(),
            "{edges:?}"
        );
    }
}

#[test]
fn equal_n_degree_hashes_do_not_keep_the_order_of_the_input() {
    // Hash Related Blank Node leaves out the rest of the quad, so blank nodes that no
    // automorphism exchanges can have equal N-degree hashes. Every numbering of the blank nodes
    // must still give one text and one snapshot.
    fn arrangements(rest: Vec<usize>) -> Vec<Vec<usize>> {
        if rest.is_empty() {
            return vec![Vec::new()];
        }
        (0..rest.len())
            .flat_map(|i| {
                let mut others = rest.clone();
                let first = others.remove(i);
                arrangements(others).into_iter().map(move |mut a| {
                    a.insert(0, first);
                    a
                })
            })
            .collect()
    }
    let mut cases = vec![
        r#"_:0 <u:q> "x" _:2 .
_:0 <u:q> "y" _:3 .
_:1 <u:p> "2" .
_:1 <u:q> "x" _:3 .
_:1 <u:q> "y" _:2 .
"#
        .to_string(),
        r#"_:2 <u:r> <<( _:0 <u:q> "x" )>> .
_:2 <u:r> <<( _:1 <u:q> "y" )>> .
_:3 <u:r> <<( _:0 <u:q> "y" )>> .
_:3 <u:r> <<( _:1 <u:q> "x" )>> .
"#
        .to_string(),
        // Here two permutations of one group have equal paths.
        r#"_:2 <u:q> "x" _:0 .
_:2 <u:q> "y" _:1 .
_:3 <u:q> "x" _:1 .
_:3 <u:q> "y" _:0 .
_:4 <u:q> "x" _:3 .
_:4 <u:q> "y" _:5 .
"#
        .to_string(),
    ];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for case in 0..40 {
        let doc = (0..4 + rng.below(4))
            .map(|_| {
                let (s, o) = (rng.below(4), rng.below(4));
                let value = ["x", "y"][rng.below(2) as usize];
                match (case % 2, rng.below(4)) {
                    (_, 0) => format!("_:{s} <u:p> _:{o} .\n"),
                    (0, _) => format!("_:{s} <u:q> \"{value}\" _:{o} .\n"),
                    _ => format!("_:{s} <u:r> <<( _:{o} <u:q> \"{value}\" )>> .\n"),
                }
            })
            .collect();
        cases.push(doc);
    }
    let options = CanonicalOptions::default();
    for doc in &cases {
        let nodes = if doc.contains("_:5") { 6 } else { 4 };
        let mut first = None;
        for (i, names) in arrangements((0..nodes).collect()).into_iter().enumerate() {
            let mut lines: Vec<String> = doc
                .lines()
                .map(|line| {
                    let mut parts = line.split("_:");
                    let mut out = parts.next().unwrap().to_string();
                    for part in parts {
                        let (node, rest) = part.split_at(1);
                        let name = names[node.parse::<usize>().unwrap()];
                        out.push_str(&format!("_:n{name}{rest}"));
                    }
                    out + "\n"
                })
                .collect();
            if i % 2 == 1 {
                lines.reverse();
            }
            let text = lines.concat();
            let canonical = parse_dataset(&text, Format::NQuads, None)
                .unwrap()
                .canonicalize(&options)
                .unwrap()
                .nquads()
                .to_string();
            let s = snap(&text, Format::NQuads);
            let written = serialize(&s, Format::NQuads, &Prefixes::new()).unwrap();
            let digest = s.content_digest();
            assert_eq!(
                snap(&written, Format::NQuads).content_digest(),
                digest,
                "{text}"
            );
            assert_eq!(
                canonicalize(&s, &options).unwrap().nquads(),
                canonical,
                "{text}"
            );
            let first = first.get_or_insert_with(|| (canonical.clone(), digest));
            assert_eq!(*first, (canonical, digest), "{text}");
        }
    }
}

#[test]
fn isomorphic_blank_node_components_stay_apart() {
    // Two identical anonymous structures are two blank nodes, not one.
    let s = snap(
        "PREFIX : <http://ex/>\n:a :p [ :q 1 ] , [ :q 1 ] .",
        Format::Turtle,
    );
    assert_eq!(s.node_count(), 4);
    let nt = serialize(&s, Format::NTriples, &Prefixes::new()).unwrap();
    assert_eq!(nt.lines().count(), 4, "{nt}");
}

#[test]
fn annotations_that_would_lose_values_stay_triples() {
    let s = snap(
        "PREFIX : <http://ex/>\n:s :p :o {| :x \"1\" , \"2\" |} .",
        Format::Turtle,
    );
    let nt = serialize(&s, Format::NTriples, &Prefixes::new()).unwrap();
    assert!(
        nt.contains("<http://ex/x> \"1\" .") && nt.contains("<http://ex/x> \"2\" ."),
        "{nt}"
    );
    assert_eq!(nt.lines().count(), 4, "{nt}");
}

#[test]
fn attributes_that_would_not_fold_back_are_rejected() {
    // The reifier of the triple would relate to two things.
    let mut g = Graph::new_multi(true);
    g.add_nodes(["http://ex/a", "http://ex/b"]).unwrap();
    let attrs = [(RDF_REIFIES, crate::Value::from("note"))];
    g.add_parallel_edge("http://ex/a", "http://ex/b", Some("http://ex/p"), 1, attrs)
        .unwrap();
    let e = to_dataset(&g.commit("")).unwrap_err();
    assert!(e.to_string().contains("is reserved"), "{e}");
}

#[test]
fn reifier_labels_avoid_blank_nodes_inside_triple_terms() {
    let (a, b, p) = ("http://ex/a", "http://ex/b", "http://ex/p");
    let mut g = Graph::new_multi(true);
    g.add_nodes([a, b]).unwrap();
    g.add_parallel_edge(a, b, Some(p), 1, [("k", crate::Value::from("v"))])
        .unwrap();
    let nq = to_dataset(&g.commit("")).unwrap().to_nquads();
    let reifier = nq.lines().last().unwrap().split(' ').next().unwrap();
    // The only mention of another blank node with this label.
    let term = format!("<<( {reifier} <{p}> <{b}> )>>");
    g.add_node(&term).unwrap();
    g.add_parallel_edge(a, &term, Some(p), 1, None::<(&str, crate::Value)>)
        .unwrap();
    let nq = to_dataset(&g.commit("")).unwrap().to_nquads();
    assert!(
        nq.contains(&format!("\n{reifier}x1 <{RDF_REIFIES}> ")),
        "{nq}"
    );
}

#[test]
fn reimports_remove_dropped_triples_between_kept_nodes() {
    let v1 = "<http://ex/s> <http://ex/p> <http://ex/o> .\n<http://ex/s> <http://ex/q> <http://ex/o> .\n";
    let v2 = "<http://ex/s> <http://ex/p> <http://ex/o> .\n";
    let mut g = Graph::new_multi(true);
    load_into(&mut g, v1, Format::NTriples, &ParseOptions::default()).unwrap();
    g.commit("v1");
    load_into(&mut g, v2, Format::NTriples, &ParseOptions::default()).unwrap();
    let s = g.commit("v2");
    assert_eq!(
        s.content_digest(),
        snap(v2, Format::NTriples).content_digest()
    );
}

/// Whatever a workspace holds, also what RDF has no place for, a document replaces it with the
/// smallest change set, and what stays is not written again.
#[test]
fn a_document_replaces_random_content_with_the_smallest_change() {
    use crate::{Value, diff, diff_by_content};
    use std::sync::Arc;
    let mut rng = Rng(77);
    let options = ParseOptions::default();
    let mut kept = 0;
    for round in 0..120 {
        let n = 1 + rng.below(9);
        let id = |i: u64| format!("urn:n{}", i * 7 % 10);
        let mut g = Graph::new_multi(true);
        if round % 3 == 0 {
            // Handles in an order of their own, and some that no node uses.
            g.add_nodes((0..40).rev().map(|i| format!("urn:n{i}")))
                .unwrap();
            g = g.commit("").branch();
            let all = g.commit("").nodes();
            g.remove_nodes(all).unwrap();
        }
        g.add_nodes((0..n).map(id)).unwrap();
        for _ in 0..rng.below(3 * n) {
            let (u, v) = (id(rng.below(n)), id(rng.below(n)));
            let (key, w) = (format!("urn:p{}", rng.below(3)), 1 + rng.below(5) / 4);
            let attrs = [("k", Value::Int(rng.below(2) as i64))];
            let attrs = attrs[..(rng.below(5) / 4) as usize].to_vec();
            let _ = g.add_parallel_edge(&u, &v, Some(&key), w, attrs);
        }
        if rng.below(3) == 0 {
            g.set_node_attr(&id(rng.below(n)), "color", "red").unwrap();
        }
        let before = g.commit("before");
        // Triples of the workspace and others, between its nodes and others.
        let mut document: String = (0..rng.below(2 * n))
            .map(|_| {
                let (u, v, p) = (id(rng.below(n + 1)), id(rng.below(n + 1)), rng.below(4));
                format!("<{u}> <urn:p{p}> <{v}> .\n")
            })
            .collect();
        for e in before.parallel_edges().unwrap() {
            if rng.below(3) > 0 {
                document += &format!("<{}> <{}> <{}> .\n", e.u, e.key, e.v);
            }
        }
        let mut w = before.branch();
        load_into(&mut w, &document, Format::NTriples, &options).unwrap();
        let after = w.commit("");
        let fresh = snap(&document, Format::NTriples);
        assert_eq!(after.to_bytes(), fresh.to_bytes(), "round {round}");
        let change = diff(&before, &after).unwrap();
        assert_eq!(change, diff_by_content(&before, &fresh).unwrap());
        for (u, v, _) in after.edges() {
            let now = after.edge_attrs(&u, &v).unwrap();
            if before.has_edge(&u, &v) && *before.edge_attrs(&u, &v).unwrap() == *now {
                assert!(Arc::ptr_eq(&before.edge_attrs(&u, &v).unwrap(), &now));
                kept += 1;
            }
        }
        // Nothing is left to do for the same document.
        load_into(&mut w, &document, Format::NTriples, &options).unwrap();
        assert!(!w.has_uncommitted_edits(), "round {round}");
    }
    assert!(kept > 100, "{kept}");
}

#[test]
fn appended_blank_nodes_are_new_ones() {
    // The document uses the label that the workspace gave to its blank node.
    let mut g = Graph::new_multi(true);
    let mut doc = "_:x <http://ex/name> \"Ann\" .\n".to_string();
    for copies in 1..4 {
        append_into(&mut g, &doc, Format::NTriples, &ParseOptions::default()).unwrap();
        let held = to_dataset(&g.commit("")).unwrap();
        assert_eq!((held.len(), held.blank_node_count()), (copies, copies));
        doc = held.to_nquads().lines().next().unwrap().to_string();
    }
}

#[test]
fn control_characters_round_trip_through_every_format() {
    let s = snap(
        "<http://ex/s> <http://ex/p> \"a\\rb\\u0000c\\td\\u007F\\\"e\\\\\" .\n",
        Format::NTriples,
    );
    for format in [
        Format::NTriples,
        Format::NQuads,
        Format::Turtle,
        Format::TriG,
    ] {
        let text = serialize(&s, format, &Prefixes::new()).unwrap();
        assert_eq!(
            snap(&text, format).content_digest(),
            s.content_digest(),
            "{format:?}: {text}"
        );
    }
}

#[test]
fn language_tags_are_case_insensitive() {
    let s = snap(
        "<http://ex/s> <http://ex/p> \"x\"@EN-gb , \"x\"@en-GB .",
        Format::Turtle,
    );
    let nt = serialize(&s, Format::NTriples, &Prefixes::new()).unwrap();
    assert_eq!(nt, "<http://ex/s> <http://ex/p> \"x\"@en-gb .\n");
}

#[test]
fn generated_labels_leave_out_those_of_the_document() {
    // `_:g0` is another node than the ones without a label, also before it occurs.
    let doc = "[] <http://ex/p> [] . _:g0 <http://ex/q> _:g2 .";
    let d = parse_dataset(doc, Format::Turtle, None).unwrap();
    let expected = "_:g0 <http://ex/q> _:g2 .\n_:g1 <http://ex/p> _:g3 .\n";
    assert_eq!(d.to_nquads(), expected);
}

#[test]
fn documents_at_the_nesting_limit_can_be_read_back() {
    // The parser counts the brackets of a blank node and the triple terms inside them together.
    let mut object = "<http://ex/o>".to_string();
    for _ in 0..MAX_NESTING {
        object = format!("<<( <http://ex/s> <http://ex/p> {object} )>>");
    }
    let doc = format!("<http://ex/a> <http://ex/q> _:b .\n_:b <http://ex/q> {object} .\n");
    let s = snap(&doc, Format::NTriples);
    for format in [Format::Turtle, Format::TriG] {
        let text = serialize(&s, format, &Prefixes::new()).unwrap();
        assert_eq!(snap(&text, format).content_digest(), s.content_digest());
    }
}

#[test]
fn the_work_limit_stops_canonicalization() {
    let mut doc = String::new();
    for i in 0..5 {
        for j in 0..5 {
            if i != j {
                doc.push_str(&format!("_:e{i} <http://ex/p> _:e{j} .\n"));
            }
        }
    }
    let d = parse_dataset(&doc, Format::NQuads, None).unwrap();
    let limited = CanonicalOptions {
        work_limit: Some(1_000),
        ..CanonicalOptions::default()
    };
    assert!(matches!(
        d.canonicalize(&limited),
        Err(Error::LimitExceeded(_))
    ));
    assert!(d.canonicalize(&CanonicalOptions::default()).unwrap().work() > 1_000);
}

#[test]
fn a_turtle_document_round_trips_through_canonical_nquads() {
    let doc = r#"
        PREFIX ex: <http://example.org/>
        ex:a ex:p ex:b , "x"@EN , 42 , [ ex:q ( 1 2 ) ] .
        ex:a ex:r ex:b {| ex:source "s" |} .
    "#;
    let s = snap(doc, Format::Turtle);
    let nq = serialize(&s, Format::NQuads, &Prefixes::new()).unwrap();
    let back = snap(&nq, Format::NQuads);
    assert_eq!(back.content_digest(), s.content_digest());
    let ttl = serialize(&s, Format::Turtle, &Prefixes::new()).unwrap();
    let again = snap(&ttl, Format::Turtle);
    assert_eq!(again.content_digest(), s.content_digest(), "{ttl}");
}

#[test]
fn nested_property_lists_line_up() {
    let doc = r#"@prefix ex: <http://ex/> .

ex:a ex:p ex:b ;
    ex:q [
        ex:r 1 ;
        ex:s [
            ex:t 2 ;
            ex:u 3
        ]
    ] .

[
    ex:v 4 ;
    ex:w 5
] .
"#;
    let mut prefixes = Prefixes::new();
    prefixes.insert("ex", "http://ex/").unwrap();
    let written = serialize(&snap(doc, Format::Turtle), Format::Turtle, &prefixes).unwrap();
    assert_eq!(written, doc);
}

#[test]
fn entity_expansion_stops_billion_laughs_and_quadratic_blowup() {
    // Classic exponential entity chain ("billion laughs").
    let mut dtd = String::from("<!DOCTYPE rdf:RDF [\n  <!ENTITY lol0 \"lol\">\n");
    for i in 1..=9 {
        let prev = format!("&lol{};", i - 1);
        dtd.push_str(&format!("  <!ENTITY lol{i} \"{}\">\n", prev.repeat(10)));
    }
    dtd.push_str("]>\n");
    let laughs = format!(
        "{dtd}<rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:ex=\"http://ex/\">\
         <rdf:Description rdf:about=\"http://ex/s\"><ex:p>&lol9;</ex:p></rdf:Description></rdf:RDF>"
    );
    assert!(matches!(
        parse_dataset(&laughs, Format::RdfXml, None),
        Err(Error::RdfSyntax { .. })
    ));

    // Quadratic blowup: one 32 KiB entity referenced 64 times (> 2 MiB > 1 MiB budget for small input).
    let chunk = "a".repeat(32_768);
    let refs = "&big;".repeat(64);
    let blowup = format!(
        "<!DOCTYPE rdf:RDF [ <!ENTITY big \"{chunk}\"> ]>\n\
         <rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:ex=\"http://ex/\">\
         <rdf:Description rdf:about=\"http://ex/s\"><ex:p>{refs}</ex:p></rdf:Description></rdf:RDF>"
    );
    assert!(matches!(
        parse_dataset(&blowup, Format::RdfXml, None),
        Err(Error::RdfSyntax { .. })
    ));
}

#[test]
fn rdf_id_uniqueness_is_checked_per_resolved_base() {
    let dup = format!(
        "<rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:ex=\"http://ex/\" xml:base=\"http://ex/doc\">\
         <rdf:Description rdf:ID=\"same\"/>\
         <rdf:Description rdf:about=\"http://ex/other\"><ex:p rdf:ID=\"same\">v</ex:p></rdf:Description>\
         </rdf:RDF>"
    );
    assert!(matches!(
        parse_dataset(&dup, Format::RdfXml, None),
        Err(Error::RdfSyntax { .. })
    ));

    let distinct_bases = format!(
        "<rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:ex=\"http://ex/\">\
         <rdf:Description xml:base=\"http://ex/one\" rdf:ID=\"same\" ex:p=\"1\"/>\
         <rdf:Description xml:base=\"http://ex/two\" rdf:ID=\"same\" ex:p=\"2\"/>\
         </rdf:RDF>"
    );
    let ds = parse_dataset(&distinct_bases, Format::RdfXml, None).unwrap();
    assert_eq!(ds.len(), 2);
}

#[test]
fn rdfxml_generated_labels_avoid_document_and_entity_node_ids() {
    let doc = format!(
        "<!DOCTYPE rdf:RDF [ <!ENTITY b1 \"g1\"> ]>\n\
         <rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:ex=\"http://ex/\">\
           <rdf:Description><ex:p><rdf:Description/></ex:p></rdf:Description>\
           <rdf:Description rdf:nodeID=\"g0\"><ex:q rdf:nodeID=\"&b1;\"/></rdf:Description>\
         </rdf:RDF>"
    );
    let ds = parse_dataset(&doc, Format::RdfXml, None).unwrap();
    assert_eq!(ds.blank_node_count(), 4, "{}", ds.to_nquads());

    // The label counts as the attribute has it when its references are replaced.
    let anonymous = "<ex:A/>";
    for (dtd, id) in [
        ("", "g0"),
        ("", "g&#48;"),
        ("", "&#x67;0"),
        ("<!ENTITY g \"g\"><!ENTITY n \"&#48;\">", "&g;&n;"),
    ] {
        let named = format!("<ex:B rdf:nodeID=\"{id}\"/>");
        let annotated = format!(
            "<ex:B rdf:about=\"http://ex/s\"><ex:p rdf:annotationNodeID=\"{id}\">v</ex:p></ex:B>"
        );
        for (nodes, blank) in [
            (format!("{anonymous}{named}"), 2),
            (format!("{named}{anonymous}"), 2),
            (format!("{anonymous}{annotated}"), 2),
        ] {
            let doc = format!(
                "<!DOCTYPE rdf:RDF [{dtd}]><rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:ex=\"http://ex/\" \
                 rdf:version=\"1.2\">{nodes}</rdf:RDF>"
            );
            let ds = parse_dataset(&doc, Format::RdfXml, None).unwrap();
            assert_eq!(ds.blank_node_count(), blank, "{doc}\n{}", ds.to_nquads());
        }
    }
}

#[test]
fn text_after_a_reference_to_an_entity_stays_whatever_its_name() {
    for name in ["e", "\u{e9}", "\u{5b9f}", "\u{5b9f}\u{4f53}"] {
        for (value, expected) in [
            (format!("&{name};X"), "zX"),
            (format!("&{name};"), "z"),
            ("&b;".to_string(), "zX"),
            (format!("&b;&{name};Y"), "zXzY"),
        ] {
            let doc = format!(
                "<!DOCTYPE e:A [<!ENTITY {name} \"z\"><!ENTITY b \"&{name};X\">]>\
                 <e:A xmlns:e=\"urn:\" xmlns:rdf=\"{RDF}\" rdf:about=\"urn:s\" e:p=\"{value}\"/>"
            );
            let nquads = parse_dataset(&doc, Format::RdfXml, None)
                .unwrap()
                .to_nquads();
            assert!(
                nquads.contains(&format!("<urn:p> \"{expected}\" .")),
                "{doc}\n{nquads}"
            );
        }
    }
}

/// XML 1.0 §3.3 and §5.1: also a processor that does not validate supplies the defaults of the internal subset.
#[test]
fn default_attributes_of_the_internal_subset_are_supplied() {
    let read = |dtd: &str, attributes: &str| {
        let doc = format!(
            "<!DOCTYPE rdf:RDF [{dtd}]><rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:e=\"urn:\"><e:A{attributes}/></rdf:RDF>"
        );
        parse_dataset(&doc, Format::RdfXml, None).map(|d| d.to_nquads())
    };
    for (dtd, attributes, explicit) in [
        ("<!ATTLIST e:A e:p CDATA \"x\">", "", " e:p=\"x\""),
        ("<!ATTLIST e:A e:p CDATA 'x'>", " e:p=\"y\"", " e:p=\"y\""),
        (
            "<!ATTLIST e:A e:p CDATA #FIXED \" x  y \" rdf:about CDATA \"urn:s\">",
            "",
            " e:p=\" x  y \" rdf:about=\"urn:s\"",
        ),
        // The first declaration of an attribute counts, and the declarations of an element add up.
        (
            "<!ATTLIST e:A e:p CDATA #IMPLIED><!ATTLIST e:A e:p CDATA \"x\" e:q CDATA \"z\"><!ATTLIST e:B e:r CDATA \"\">",
            "",
            " e:q=\"z\"",
        ),
        // Spaces around and between the tokens of another type do not count, wherever the value comes from.
        (
            "<!ATTLIST e:A e:p NMTOKENS \" x  y \" e:q ( a | b ) #REQUIRED e:r NOTATION (n) #IMPLIED>",
            " e:q=\" a \"",
            " e:p=\"x y\" e:q=\"a\"",
        ),
        // A default declares a prefix, too.
        (
            "<!ENTITY n \"urn:f:\"><!ATTLIST e:A xmlns:f CDATA \"&n;\" f:p CDATA \"&#60;&n;>\">",
            "",
            " xmlns:f=\"urn:f:\" f:p=\"&lt;urn:f:>\"",
        ),
        ("<!ATTLIST e:A>", "", ""),
    ] {
        assert_eq!(
            read(dtd, attributes).unwrap(),
            read("", explicit).unwrap(),
            "{dtd}"
        );
    }
    for dtd in [
        "<!ATTLIST e:A e:p>",
        "<!ATTLIST e:A e:p TEXT \"x\">",
        "<!ATTLIST e:A e:p CDATA x>",
        "<!ATTLIST e:A e:p CDATA #DEFAULT \"x\">",
        "<!ATTLIST e:A e:p (a|) \"a\">",
        "<!ATTLIST e:A e:p CDATA \"x\"e:q CDATA \"y\">",
        "<!ATTLIST e:A e:p CDATA \"<\">",
        "<!ATTLIST e:A e:p CDATA \"&later;\"><!ENTITY later \"x\">",
    ] {
        assert!(
            matches!(read(dtd, ""), Err(Error::RdfSyntax { .. })),
            "{dtd}"
        );
    }

    // Many elements with a long default are stopped as many references to a long entity are.
    let long = "a".repeat(32_768);
    let doc = format!(
        "<!DOCTYPE rdf:RDF [<!ATTLIST e:A e:p CDATA \"{long}\">]><rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:e=\"urn:\">\
         {}</rdf:RDF>",
        "<e:A/>".repeat(64)
    );
    let error = parse_dataset(&doc, Format::RdfXml, None).unwrap_err();
    assert!(error.to_string().contains("expansion limit"), "{error}");
}

#[test]
fn an_entity_may_end_with_an_empty_element() {
    let read = |content: &str| {
        let doc = format!(
            "<!DOCTYPE e:A [<!ENTITY t \"{content}\">]><e:A xmlns:e=\"urn:\" xmlns:rdf=\"{RDF}\" \
             rdf:about=\"urn:s\"><e:p rdf:parseType=\"Literal\">&t;</e:p></e:A>"
        );
        parse_dataset(&doc, Format::RdfXml, None).map(|d| d.to_nquads())
    };
    let expected = read("<b></b>").unwrap();
    assert!(expected.contains("\"<b></b>\"^^"), "{expected}");
    assert_eq!(read("<b/>").unwrap(), expected);
    assert!(
        read("<a><b/></a>")
            .unwrap()
            .contains("\"<a><b></b></a>\"^^")
    );
    for unclosed in ["<b>", "<b><b/>"] {
        let error = read(unclosed).unwrap_err().to_string();
        assert!(error.contains("unclosed XML element"), "{error}");
    }
}

#[test]
fn xml_literals_are_written_inline_only_as_deep_as_they_can_be_read() {
    let mut inline = 0;
    for depth in 246..=257 {
        let literal = format!(
            "\"{}{}\"^^<{RDF}XMLLiteral>",
            "<a>".repeat(depth),
            "</a>".repeat(depth)
        );
        for statement in [
            format!("<urn:s> <urn:p> {literal} ."),
            format!("<urn:s> <urn:p> [ <urn:p> {literal} ] ."),
            format!("<urn:s> <urn:p> [ <urn:p> [ <urn:p> {literal} ] ] ."),
            format!("<urn:s> <urn:p> <<( <urn:s> <urn:p> {literal} )>> ."),
            format!("<urn:s> <urn:p> ( {literal} ) ."),
        ] {
            let s = snap(&statement, Format::Turtle);
            let xml = serialize(&s, Format::RdfXml, &Prefixes::new()).unwrap();
            assert_eq!(
                snap(&xml, Format::RdfXml).content_digest(),
                s.content_digest(),
                "{depth}: {xml}"
            );
            inline += usize::from(xml.contains("parseType=\"Literal\""));
        }
        let s = snap(&format!("<urn:s> <urn:p> {literal} ."), Format::Turtle);
        let xml = serialize(&s, Format::RdfXml, &Prefixes::new()).unwrap();
        assert_eq!(xml.contains("parseType=\"Literal\""), depth <= 253);
    }
    assert!(inline > 20, "{inline}");
}

#[test]
fn the_xml_declaration_names_one_encoding_and_the_bytes_have_it() {
    let read = |declaration: &str, value: &str| {
        let doc =
            format!("<?xml version=\"1.0\"{declaration}?><e:A xmlns:e=\"urn:\" e:p=\"{value}\"/>");
        let text = decode_xml(doc.as_bytes())?;
        parse_dataset(&text, Format::RdfXml, None).map(|d| d.len())
    };
    let utf8 = " encoding=\"UTF-8\"";
    assert_eq!(read(utf8, "\u{e9}").unwrap(), 2);
    assert_eq!(read(" encoding=\"us-ascii\"", "e").unwrap(), 2);
    assert!(read(&utf8.repeat(2), "e").is_err());
    let Err(Error::RdfSyntax { offset, column, .. }) = read(" encoding=\"US-ASCII\"", "\u{e9}")
    else {
        panic!("not ASCII")
    };
    assert_eq!((offset, column), (66, 67));
}

#[test]
fn errors_in_utf16_count_the_bytes_of_the_input() {
    for value in ["", "\u{1f600}", "\u{e9}\u{5b9f}"] {
        let doc = format!("<e:A xmlns:e=\"urn:\" e:p=\"{value}\"></e:B>");
        let before = doc[..doc.find("</").unwrap()].encode_utf16().count();
        for order in [u16::to_le_bytes, u16::to_be_bytes] {
            let units = std::iter::once(0xfeff).chain(doc.encode_utf16());
            let bytes: Vec<u8> = units.flat_map(order).collect();
            let text = decode_xml(&bytes).unwrap();
            let error = parse_dataset(&text, Format::RdfXml, None).unwrap_err();
            let Error::RdfSyntax { offset, .. } = utf16_error(error, &text) else {
                panic!("a syntax error")
            };
            assert_eq!(offset, 2 + 2 * before, "{doc}");
        }
    }
}

#[test]
fn rdfxml_preserves_whitespace_and_canonical_xml_literals() {
    let s = snap(
        "<http://ex/s> <http://ex/p> \"a\\rb\\r\\nc\\td]]>e\" .\n\
         <http://ex/s> <http://ex/q> \"<br/>\"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#XMLLiteral> .\n\
         <http://ex/s> <http://ex/r> \"<br></br>\"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#XMLLiteral> .\n",
        Format::NTriples,
    );
    let xml = serialize(&s, Format::RdfXml, &Prefixes::new()).unwrap();
    assert!(xml.contains("rdf:parseType=\"Literal\"><br></br>"), "{xml}");
    assert_eq!(
        snap(&xml, Format::RdfXml).content_digest(),
        s.content_digest()
    );
}

#[test]
fn rdf12_xml_constructs_follow_version_scoping() {
    // Without rdf:version="1.2" (or "1.2-basic"), its:dir and parseType="Triple" do not apply.
    let v11 = format!(
        "<rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:ex=\"http://ex/\" xmlns:its=\"http://www.w3.org/2005/11/its\" \
           xml:lang=\"en\" its:version=\"2.0\" its:dir=\"rtl\">\
           <rdf:Description rdf:about=\"http://ex/s\" ex:label=\"hi\">\
             <ex:ignored rdf:parseType=\"Triple\">\
               <rdf:Description rdf:about=\"http://ex/a\"><ex:p rdf:resource=\"http://ex/b\"/></rdf:Description>\
             </ex:ignored>\
           </rdf:Description>\
         </rdf:RDF>"
    );
    let d11 = parse_dataset(&v11, Format::RdfXml, None).unwrap();
    assert_eq!(
        d11.to_nquads(),
        "<http://ex/s> <http://ex/label> \"hi\"@en .\n"
    );

    let v12 = v11.replacen("<rdf:RDF ", "<rdf:RDF rdf:version=\"1.2\" ", 1);
    let d12 = parse_dataset(&v12, Format::RdfXml, None).unwrap();
    assert_eq!(
        d12.to_nquads(),
        "<http://ex/s> <http://ex/ignored> <<( <http://ex/a> <http://ex/p> <http://ex/b> )>> .\n\
         <http://ex/s> <http://ex/label> \"hi\"@en--rtl .\n"
    );
}

/// A line of the document ends with a line feed, whatever the file has. A carriage return that an entity stands for
/// comes from a reference and stays. In an attribute, both are spaces.
#[test]
fn line_ends_are_normalized_in_the_document_and_not_in_entities() {
    let document = |used: &str| {
        format!(
            "<!DOCTYPE rdf:RDF [\r\n<!ENTITY cr \"&#13;\"><!ENTITY crlf \"&#13;&#10;\"><!ENTITY raw \"x\r\ny\">\
             <!ENTITY cdata \"<![CDATA[&#13;]]>\"><!ENTITY broken \"&none;\"> ]>\r\n\
             <rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:e=\"http://e/\"><rdf:Description rdf:about=\"http://e/s\" \
             e:a=\"[&cr;|&crlf;|&raw;|&#13;|\r\n]\"><e:p>[&cr;|&crlf;|&raw;|&#13;|\r\n|&cdata;]{used}</e:p>\
             </rdf:Description></rdf:RDF>"
        )
    };
    let read = |used: &str| parse_dataset(&document(used), Format::RdfXml, None);
    assert_eq!(
        read("").unwrap().to_nquads(),
        "<http://e/s> <http://e/a> \"[ |  |x y|\\r| ]\" .\n\
         <http://e/s> <http://e/p> \"[\\r|\\r\\n|x\\ny|\\r|\\n|\\r]\" .\n"
    );
    // An entity that refers to nothing is an error where it is used.
    let error = read("&broken;").unwrap_err().to_string();
    assert!(error.contains("undeclared entity '&none;'"), "{error}");
}

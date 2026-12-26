//! Unit tests of the RDF module, including the named tests of the mutation controls.

use super::*;

fn snap(doc: &str, format: Format) -> Snapshot {
    parse(doc, format, &ParseOptions::default(), "").unwrap()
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

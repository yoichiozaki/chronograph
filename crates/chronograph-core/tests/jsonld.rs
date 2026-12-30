//! JSON-LD at the RDF boundary. The W3C manifests run in jsonld_w3c.rs.

use std::collections::BTreeSet;
use std::time::Duration;

use chronograph_core::rdf::jsonld::{Options, RdfDirection};
use chronograph_core::rdf::{
    self, CanonicalOptions, Format, ParseOptions, Prefixes, RDF, Term, xsd,
};
use chronograph_core::{Error, Graph, cancel};

fn dataset(doc: &str) -> rdf::Dataset {
    rdf::parse_dataset(doc, Format::JsonLd, None).unwrap()
}

#[test]
fn compaction_preserves_unmatched_values_and_list_indexes() {
    let ld = Options {
        context: Some(r#"{"p":{"@id":"urn:p","@container":"@list"},"q":{"@id":"urn:q","@type":"@id"},"@language":"en"}"#.into()),
        ..Options::default()
    };
    let doc = r#"{"@id":"urn:s","urn:p":{"@list":[1],"@index":"first"},"urn:q":[{"@id":"urn:o"},{"@value":"plain"}]}"#;
    let compact = ld.compact(doc, None).unwrap();
    assert!(compact.contains(r#""@index":"first""#), "{compact}");
    assert!(compact.contains(r#""q":"urn:o""#), "{compact}");
    let data = dataset(doc);
    assert_eq!(dataset(&compact), data);
    let written = ld.write(&data).unwrap();
    assert!(written.contains(r#""p":["#), "{written}");
    assert_eq!(dataset(&written), data);
}

#[test]
fn protected_list_terms_do_not_combine_separate_lists() {
    let data = dataset(r#"{"@id":"urn:s","urn:items":[{"@list":[1]},{"@list":[2]}],"urn:p":"x"}"#);
    let ld = Options {
        context: Some(
            r#"{"@protected":true,"items":{"@id":"urn:items","@container":"@list"},"p":"urn:p"}"#
                .into(),
        ),
        ..Options::default()
    };
    let written = ld.write(&data).unwrap();
    assert!(written.contains(r#""p":"x""#), "{written}");
    assert!(written.contains(r#""urn:items":["#), "{written}");
    assert!(
        dataset(&written)
            .is_isomorphic(&data, &Default::default())
            .unwrap()
    );
}

#[test]
fn dropped_statements_point_to_the_key_or_value_that_failed() {
    use rdf::DropReason::*;
    for (line, token, value, reason) in [
        (
            r#"{"\u006eame":"Ada"}"#,
            r#""\u006eame""#,
            "name",
            UnmappedProperty,
        ),
        (r#"{"urn:é":[null]}"#, "null", "null", NullValue),
        (r#"{"urn:p":{"@value":null}}"#, "null", "null", NullValue),
        (r#"{"@value":"alone"}"#, r#""alone""#, "alone", FreeFloating),
        (r#"{"@id":"urn:x"}"#, r#""urn:x""#, "urn:x", FreeFloating),
        (r#"{"@list":[1,2]}"#, r#""@list""#, "@list", FreeFloating),
        (r#"{"@id":"s","urn:p":1}"#, r#""s""#, "s", RelativeIri),
        (r#"{"@type":["T"]}"#, r#""T""#, "T", RelativeIri),
        (r#"{"urn:p":{"@id":"x"}}"#, r#""x""#, "x", RelativeIri),
        (r#"{"urn:a b":1}"#, r#""urn:a b""#, "urn:a b", InvalidIri),
        (r#"{"_:p":2}"#, r#""_:p""#, "_:p", BlankPredicate),
        (
            r#"{"@context":{"p":{"@id":"urn:p","@container":"@id"}},"p":{"rel":{}}}"#,
            r#""rel""#,
            "rel",
            RelativeIri,
        ),
        (
            r#"{"@context":{"p":{"@id":"urn:p","@container":"@language"}},"p":{"a b":"x"}}"#,
            r#""a b""#,
            "a b",
            InvalidLanguage,
        ),
        (
            r#"{"urn:p":{"@value":"x","@language":"a b"}}"#,
            r#""a b""#,
            "a b",
            InvalidLanguage,
        ),
    ] {
        let doc = format!("\r\n  {line}");
        let offset = doc.find(token).unwrap();
        let column = doc[2..offset].chars().count() + 1;
        let options = Options {
            dropped: Some(rdf::Dropped::default()),
            ..Options::default()
        };
        assert!(options.parse_dataset(&doc, None).unwrap().is_empty());
        let dropped = options.dropped.unwrap();
        assert_eq!(dropped.count(), 1, "{line}");
        let entries = dropped.entries();
        let entry = &entries[0];
        assert_eq!(
            (entry.reason, entry.value.as_str()),
            (reason, value),
            "{line}"
        );
        assert_eq!(
            (entry.line, entry.column, entry.offset),
            (2, column, offset),
            "{line}"
        );
        let strict = Options {
            dropped: Some(rdf::Dropped::error()),
            ..Options::default()
        };
        assert!(
            matches!(
                strict.parse_dataset(&doc, None),
                Err(Error::RdfSyntax { line: 2, column: c, offset: o, .. }) if c == column && o == offset
            ),
            "{line}"
        );
    }
}

#[test]
fn a_graph_container_keeps_the_link_but_not_a_free_floating_list() {
    let doc = r#"{"@context":{"g":{"@id":"urn:g","@container":"@graph"}},"g":{"@list":[1]}}"#;
    let options = Options {
        dropped: Some(rdf::Dropped::default()),
        ..Options::default()
    };
    let data = options.parse_dataset(doc, None).unwrap();
    assert_eq!(data.to_nquads(), "_:g0 <urn:g> _:g1 .\n");
    let dropped = options.dropped.unwrap();
    assert_eq!(dropped.count(), 1);
    let entries = dropped.entries();
    assert_eq!(entries[0].reason, rdf::DropReason::FreeFloating);
    assert_eq!(entries[0].offset, doc.find("\"@list\"").unwrap());
}

#[test]
fn metadata_and_json_literals_are_not_dropped_statements() {
    let doc = r#"{
        "@context":{"unused":null,"item":{"@id":"urn:p","@type":"@json"}},
        "@id":"a", "@index":"key", "item":null,
        "urn:q":{"@value":"word","@direction":"ltr"}
    }"#;
    let options = ParseOptions {
        base: Some("https://ex/".into()),
        dropped: Some(rdf::Dropped::error()),
        ..ParseOptions::default()
    };
    let data = options.parse_dataset(doc, Format::JsonLd).unwrap();
    assert_eq!(
        data.to_nquads(),
        format!(
            "<https://ex/a> <urn:p> \"null\"^^<{RDF}JSON> .\n<https://ex/a> <urn:q> \"word\" .\n"
        )
    );
}

#[test]
fn dropped_counts_all_but_keeps_only_the_first_hundred() {
    let doc = format!(
        r#"{{"@context":{{"a":null}},"@index":"key","urn:p":[{}{{"@value":null,"@type":"@json"}}]}}"#,
        "null,".repeat(107)
    );
    let options = Options {
        dropped: Some(rdf::Dropped::default()),
        ..Options::default()
    };
    assert_eq!(options.parse_dataset(&doc, None).unwrap().len(), 1);
    let dropped = options.dropped.unwrap();
    assert_eq!(dropped.count(), 107);
    let expected: Vec<_> = doc
        .match_indices("null")
        .skip(1)
        .take(100)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        dropped
            .entries()
            .iter()
            .map(|e| e.offset)
            .collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn a_colon_in_a_path_or_query_does_not_make_the_base_absolute() {
    let root = "http://example.org/root/";
    let options = ParseOptions {
        base: Some(root.into()),
        ..ParseOptions::default()
    };
    let ld = Options::default();
    let mut g = Graph::new_multi(true);
    ld.load_into(&mut g, r#"{"@id":"urn:old","urn:p":1}"#, &options)
        .unwrap();
    for (base, id, subject) in [
        ("a/b:c/", "z", "http://example.org/root/a/b:c/z"),
        ("a?url=urn:z", "#x", "http://example.org/root/a?url=urn:z#x"),
    ] {
        let doc = format!(r#"{{"@context":{{"@base":"{base}"}},"@id":"{id}","urn:p":"x"}}"#);
        let expected = format!("<{subject}> <urn:p> \"x\" .\n");
        for input in [&doc, &doc.replace(base, &format!("{root}{base}"))] {
            assert_eq!(
                ld.parse_dataset(input, Some(root)).unwrap().to_nquads(),
                expected
            );
        }
        ld.load_into(&mut g, &doc, &options).unwrap();
        assert_eq!(
            rdf::serialize(&g.commit("replacement"), Format::NTriples, &Prefixes::new()).unwrap(),
            expected
        );
    }
}

#[test]
fn native_integers_outside_binary64_stay_typed_strings() {
    let ld = Options {
        use_native_types: true,
        ..Options::default()
    };
    for zeros in [308, 309] {
        let digits = format!("1{}", "0".repeat(zeros));
        let nq = format!("<urn:s> <urn:p> \"{digits}\"^^<{}> .", xsd::INTEGER);
        let source = rdf::parse_dataset(&nq, Format::NQuads, None).unwrap();
        let written = ld.write(&source).unwrap();
        let result = dataset(&written);
        if zeros == 308 {
            assert!(written.contains(&format!(r#""@value":{digits}"#)));
            assert_eq!(
                result.to_nquads(),
                format!("<urn:s> <urn:p> \"1.0E308\"^^<{}> .\n", xsd::DOUBLE)
            );
        } else {
            assert_eq!(result, source);
        }
    }
}

#[test]
fn contexts_are_resolved_at_their_definition_and_never_fetched() {
    let mut ld = Options::default();
    let base = Some("https://example.org/doc");
    let doc = r#"{"@context":"defs/person","@id":"ann","child":{"@id":"ben","label":"Ben"}}"#;
    ld.contexts.insert(
        "https://example.org/defs/person".into(),
        r#"{"@context":{"@base":"urn:ignored:","child":{"@id":"urn:child","@context":"name"}}}"#
            .into(),
    );
    let error = ld.parse_dataset(doc, base).unwrap_err().to_string();
    assert!(
        error.contains("invalid scoped context") && error.contains("https://example.org/defs/name"),
        "{error}"
    );
    ld.contexts.insert(
        "https://example.org/defs/name".into(),
        r#"{"@context":{"@import":"common","label":"urn:name"}}"#.into(),
    );
    ld.contexts.insert(
        "https://example.org/defs/common".into(),
        r#"{"@context":{"label":"urn:old"}}"#.into(),
    );
    assert_eq!(
        ld.parse_dataset(doc, base).unwrap().to_nquads(),
        "<https://example.org/ann> <urn:child> <https://example.org/ben> .\n<https://example.org/ben> <urn:name> \"Ben\" .\n"
    );
    ld.expand_context = Some(r#"{"code":"urn:code"}"#.into());
    let mut g = Graph::new_multi(true);
    ld.load_into(
        &mut g,
        r#"{"@id":"urn:s","code":3}"#,
        &ParseOptions::default(),
    )
    .unwrap();
    ld.append_into(
        &mut g,
        r#"{"@id":"urn:s","code":"A"}"#,
        &ParseOptions::default(),
    )
    .unwrap();
    let s = g.commit("two documents");
    assert_eq!(
        rdf::serialize(&s, Format::NTriples, &Prefixes::new()).unwrap(),
        format!(
            "<urn:s> <urn:code> \"3\"^^<{}> .\n<urn:s> <urn:code> \"A\" .\n",
            xsd::INTEGER
        )
    );
}

#[test]
fn decimal_tokens_become_integers_until_the_exact_boundary() {
    let doc = r#"{"@id":"urn:s","urn:p":[0,-0.0,9007199254740993,900719925474099300e-2,999999999999999999999,-1e21,1.25e-7,true]}"#;
    let data = dataset(doc);
    let objects: BTreeSet<_> = data
        .quads()
        .iter()
        .map(|q| q.object().to_node_id())
        .collect();
    let expected = [
        ("0", xsd::INTEGER),
        ("9007199254740993", xsd::INTEGER),
        ("999999999999999999999", xsd::INTEGER),
        ("-1.0E21", xsd::DOUBLE),
        ("1.25E-7", xsd::DOUBLE),
        ("true", xsd::BOOLEAN),
    ];
    assert_eq!(
        objects,
        expected
            .into_iter()
            .map(|(v, t)| format!("\"{v}\"^^<{t}>"))
            .collect()
    );
    assert!(rdf::parse_dataset(r#"{"urn:p":1e99999999}"#, Format::JsonLd, None).is_err());
}

/// What is said about something that has a name in RDF stays, also where the statement around it cannot be said.
#[test]
fn nodes_and_graphs_are_kept_whatever_they_stand_in() {
    let x = r#"{"@id":"http://e/x","http://e/name":"X"}"#;
    let name = "<http://e/x> <http://e/name> \"X\"";
    for doc in [
        // A list of something with a relative IRI, and one that is the value of no property.
        format!(r#"{{"@id":"book/1","http://e/author":{{"@list":[{{"@list":[{x}]}}]}}}}"#),
        format!(r#"{{"@id":"http://e/book","_:author":{{"@list":[{x}]}}}}"#),
    ] {
        assert_eq!(dataset(&doc).to_nquads(), format!("{name} .\n"), "{doc}");
    }
    // A graph with a relative IRI is left out, but not the one in it.
    let y = r#"{"@id":"http://e/y","http://e/name":"Y"}"#;
    let doc = format!(r#"{{"@id":"rel","@graph":[{y},{{"@id":"http://e/g","@graph":[{x}]}}]}}"#);
    assert_eq!(
        dataset(&doc).to_nquads(),
        format!("{name} <http://e/g> .\n")
    );
}

#[test]
fn a_set_passes_null_through_to_a_list_container() {
    for (value, count) in [
        (r#"{"@set":null}"#, 0),
        (r#"{"all":{"@set":{"@value":null}}}"#, 0),
        (r#"{"@set":[]}"#, 1),
    ] {
        let doc = format!(
            r#"{{"@context":{{"p":{{"@id":"urn:p","@container":"@list"}},"all":"@set"}},"p":{value}}}"#
        );
        assert_eq!(dataset(&doc).quads().len(), count, "{doc}");
    }
}

#[test]
fn an_array_within_a_list_is_a_list_however_it_is_written() {
    let read = |values: &str| {
        let context = r#"{"p":{"@id":"urn:p","@container":"@list"},"all":"@set"}"#;
        let data = dataset(&format!(r#"{{"@context":{context},"p":{values}}}"#));
        let canonical = data.canonicalize(&CanonicalOptions::default()).unwrap();
        canonical.nquads().to_owned()
    };
    for (written, same) in [
        (r#"[{"@set":["a"]}]"#, r#"[["a"]]"#),
        (r#"[{"@list":["a"]}]"#, r#"[["a"]]"#),
        (r#"[{"all":[{"@set":["a"]},"b"]}]"#, r#"[[["a"],"b"]]"#),
        (r#"[{"@set":[]}]"#, "[[]]"),
        // One value is no array, and a set can hold the list itself.
        (r#"[{"@set":"a"}]"#, r#"["a"]"#),
        (r#"{"@set":{"@list":["a"]}}"#, r#"["a"]"#),
        (r#"{"@set":["a"]}"#, r#"["a"]"#),
        (r#"[{"@set":null},"a"]"#, r#"["a"]"#),
    ] {
        assert_eq!(read(written), read(same), "{written}");
    }
}

#[test]
fn free_floating_items_do_not_hide_included_nodes() {
    let doc = r#"{"@included":[{"@id":"urn:a","urn:p":"x"},1,{"@value":"y"},{"@list":[2]}]}"#;
    assert_eq!(dataset(doc).to_nquads(), "<urn:a> <urn:p> \"x\" .\n");
    let error = Options::default()
        .parse_dataset(r#"{"@included":{"@value":"x"}}"#, None)
        .unwrap_err();
    assert!(error.to_string().contains("invalid @included value"));
}

#[test]
fn a_value_that_is_null_is_no_list() {
    let read = |value: &str| {
        let context = r#"{"a":{"@id":"http://e/a","@container":"@list"},"all":"@set"}"#;
        let doc = format!(r#"{{"@context":{context},"@id":"http://e/s","a":{value}}}"#);
        dataset(&doc).to_nquads()
    };
    for value in ["null", r#"{"@value":null}"#] {
        assert_eq!(read(value), "", "{value}");
    }
    for value in ["[]", "[null]", r#"{"@set":[]}"#, r#"{"all":[null]}"#] {
        let nil = format!("<http://e/s> <http://e/a> <{RDF}nil> .\n");
        assert_eq!(read(value), nil, "{value}");
    }
}

/// A term that looks like a compact IRI stands for its own IRI. That it begins like another term is no cycle.
#[test]
fn a_term_with_a_colon_does_not_ask_for_its_prefix() {
    let doc = r#"{"@context":{"ex":"ex:","ex:":"http://e/"},"@id":"http://e/s","ex":"x"}"#;
    assert_eq!(
        dataset(doc).to_nquads(),
        "<http://e/s> <http://e/> \"x\" .\n"
    );
}

#[test]
fn json_literals_use_utf16_order_and_ecmascript_numbers() {
    let doc = r#"{"urn:p":{"@type":"@json","@value":{
        "\ue000":true,"\ud83d\ude00":"\b\f\u0001",
        "x":[-0.0,333333333.33333329,1e30,4.50,2e-3,1e-27,1e-6,1e-7,1e20,1e21,1424953923781206.25]
    }}}"#;
    let ds = dataset(doc);
    let Term::Literal(literal) = ds.quads()[0].object() else {
        panic!()
    };
    assert_eq!(literal.datatype(), format!("{RDF}JSON"));
    assert_eq!(
        literal.lexical(),
        "{\"x\":[0,333333333.3333333,1e+30,4.5,0.002,1e-27,0.000001,1e-7,100000000000000000000,1e+21,1424953923781206.2],\"😀\":\"\\b\\f\\u0001\",\"\u{e000}\":true}"
    );
}

#[test]
fn json_at_the_depth_limit_stays_readable() {
    let text = format!("{}true{}", "[".repeat(64), "]".repeat(64));
    let nq = format!("<urn:a> <urn:p> \"{text}\"^^<{RDF}JSON> <urn:g> .");
    let source = rdf::parse_dataset(&nq, Format::NQuads, None).unwrap();
    let written = Options::default().write(&source).unwrap();
    assert!(written.contains(&format!("\"@type\":\"{RDF}JSON\"")));
    assert_eq!(dataset(&written), source);
}

#[test]
fn compound_value_identity_includes_the_index() {
    let ld = Options {
        rdf_direction: Some(RdfDirection::CompoundLiteral),
        ..Options::default()
    };
    let a = r#"{"@value":"x","@direction":"rtl","@index":"a"}"#;
    let b = r#"{"@value":"x","@direction":"rtl","@index":"b"}"#;
    let explicit = format!(r#"{{"@id":"urn:s","urn:p":[{a},{a},{b}]}}"#);
    let map = r#"{"@context":{"p":{"@id":"urn:p","@container":"@index","@direction":"rtl"}},
        "@id":"urn:s","p":{"a":["x","x"],"b":"x"}}"#;
    for doc in [map, &explicit] {
        let data = ld.parse_dataset(doc, None).unwrap();
        assert_eq!(data.blank_node_count(), 2);
        assert_eq!(data.quads().len(), 6);
    }
}

#[test]
fn writing_equal_compound_siblings_preserves_both_blanks() {
    let ld = Options {
        rdf_direction: Some(RdfDirection::CompoundLiteral),
        ..Options::default()
    };
    let ttl = format!(
        "@prefix rdf: <{RDF}> . <urn:s> <urn:p> [ rdf:value \"x\"; rdf:direction \"rtl\" ], [ rdf:value \"x\"; rdf:direction \"rtl\" ] ."
    );
    let source = rdf::parse_dataset(&ttl, Format::Turtle, None).unwrap();
    let written = ld.write(&source).unwrap();
    let result = ld.parse_dataset(&written, None).unwrap();
    assert_eq!(result.quads().len(), 6, "{written}");
    assert_eq!(result.blank_node_count(), 2);
}

#[test]
fn duplicate_compound_values_merge_but_list_positions_do_not() {
    let ld = Options {
        rdf_direction: Some(RdfDirection::CompoundLiteral),
        ..Options::default()
    };
    let value = r#"{"@value":"x","@direction":"rtl"}"#;
    let doc = format!(
        r#"{{"@id":"urn:s","urn:a":[{value},{value}],"urn:b":{{"@list":[{value},{value}]}}}}"#
    );
    let data = ld.parse_dataset(&doc, None).unwrap();
    assert_eq!(
        data.quads()
            .iter()
            .filter(|q| q.predicate().as_str() == "urn:a")
            .count(),
        1
    );
    assert_eq!(
        data.quads()
            .iter()
            .filter(|q| q.predicate().as_str() == format!("{RDF}direction"))
            .count(),
        3
    );
}

#[test]
fn generated_labels_do_not_capture_later_references() {
    let doc = r#"{"@id":"urn:s","urn:a":[{},{"@id":"_:g0"}],"urn:b":{"@id":"_:g1"}}"#;
    let data = dataset(doc);
    assert_eq!(data.blank_node_count(), 3);
    assert_eq!(
        data.to_nquads(),
        "<urn:s> <urn:a> _:g0 .\n<urn:s> <urn:a> _:g2 .\n<urn:s> <urn:b> _:g1 .\n"
    );
    let snapshot = rdf::parse(doc, Format::JsonLd, &ParseOptions::default(), "").unwrap();
    let expected = rdf::parse(
        "<urn:s> <urn:a> _:x, _:y ; <urn:b> _:z .",
        Format::Turtle,
        &ParseOptions::default(),
        "",
    )
    .unwrap();
    assert_eq!(snapshot.content_digest(), expected.content_digest());
}

#[test]
fn reverse_and_double_reverse_stay_in_the_named_graph() {
    let doc = r#"{"@context":{"child":{"@reverse":"urn:parent"}},"@id":"urn:g",
        "@graph":{"@id":"urn:b","@reverse":{"urn:p":{"@id":"urn:a"},"child":{"@id":"urn:c"}}}}"#;
    let mut lines = Vec::new();
    rdf::parse_quads(doc, Format::JsonLd, None, |q| {
        lines.push(q.to_nquads());
        Ok(())
    })
    .unwrap();
    assert_eq!(
        lines.concat(),
        "<urn:a> <urn:p> <urn:b> <urn:g> .\n<urn:b> <urn:parent> <urn:c> <urn:g> .\n"
    );
    for name in ["jsonld", "JSON-LD", "application/ld+json"] {
        assert_eq!(Format::from_name(name), Some(Format::JsonLd));
    }
    assert_eq!(Format::from_extension("JSONLD"), Some(Format::JsonLd));
    assert!(Format::JsonLd.has_datasets());
}

#[test]
fn the_writer_keeps_shared_cells_and_self_references_explicit() {
    let data = rdf::parse_dataset(
        &format!("PREFIX rdf: <{RDF}>\n<urn:a> <urn:p> _:cell . <urn:b> <urn:p> _:cell .
                 _:cell rdf:first 1; rdf:rest rdf:nil . _:cycle rdf:first _:cycle; rdf:rest rdf:nil ."),
        Format::Turtle, None).unwrap();
    let json = rdf::write(&data, Format::JsonLd, &Prefixes::new()).unwrap();
    for label in ["_:cell", "_:cycle"] {
        assert!(
            json.contains(&format!("\"@id\":\"{label}\",\"{RDF}first\"")),
            "{json}"
        );
    }
    assert_eq!(json.matches("\"@list\":[]").count(), 2);
    assert_eq!(dataset(&json), data);
}

#[test]
fn malformed_documents_have_locations_and_codes() {
    let doc = "\u{feff}{\"😀\":1,\r\n \"a\": ]}";
    assert_eq!(
        rdf::parse_dataset(doc, Format::JsonLd, None)
            .unwrap_err()
            .rdf_position(),
        Some((2, 7, doc.find(']').unwrap()))
    );
    for (doc, code) in [
        (r#"{"k":1,"\u006b":2}"#, "duplicate key"),
        (r#"{"@context":{"a":"b","b":"a"}}"#, "cyclic IRI mapping"),
        (r#"{"@context":{"@base":"_:b"}}"#, "invalid base IRI"),
        (r#"{"@context":{"@base":"below/"}}"#, "invalid base IRI"),
        (
            r#"[{"@id":"urn:s","@index":"A"},{"@id":"urn:s","@index":"B"}]"#,
            "conflicting indexes",
        ),
        (
            r#"{"urn:p":{"@value":1e500,"@type":"@json"}}"#,
            "invalid JSON literal",
        ),
        (
            r#"{"@context":{"@import":"https://example.org/missing"}}"#,
            "https://example.org/missing",
        ),
    ] {
        let err = rdf::parse_dataset(doc, Format::JsonLd, None).unwrap_err();
        assert!(
            matches!(&err, Error::RdfSyntax { message, .. } if message.contains(code)),
            "{err}"
        );
    }
    for bad in [
        "",
        "[0,]",
        "1e",
        "+1",
        "1.",
        "01",
        "null null",
        "[true false]",
        "{a:1}",
        r#""\udc00""#,
        r#""\ud800""#,
        r#""\ud800\u1234""#,
        r#""\u12xz""#,
        r#""\x""#,
        "\"a\nb\"",
    ] {
        assert!(
            matches!(
                rdf::parse_dataset(bad, Format::JsonLd, None),
                Err(Error::RdfSyntax { .. })
            ),
            "{bad}"
        );
    }
}

#[test]
fn a_wrong_escape_has_the_place_of_its_first_wrong_digit() {
    // The offset is that of the escape in the string, plus what is right of it.
    for (escape, right, message) in [
        ("\\u12G4", 4, "invalid Unicode escape"),
        ("\\u12", 4, "invalid Unicode escape"),
        ("\\u004\u{e9}", 5, "invalid Unicode escape"),
        ("\\u+041", 2, "invalid Unicode escape"),
        ("\\uD83D\\u00", 10, "invalid Unicode escape"),
        ("\\uDE00", 6, "unpaired surrogate"),
        ("\\uD83D!", 6, "unpaired surrogate"),
        ("\\uD83D\\u0041", 12, "unpaired surrogate"),
    ] {
        let start = "{\n\"http://e/p\":\"";
        let err = rdf::parse_dataset(&format!("{start}{escape}\"}}"), Format::JsonLd, None);
        let err = err.unwrap_err();
        let place = (2, 15 + right, start.len() + right);
        assert_eq!(err.rdf_position(), Some(place), "{escape}: {err}");
        assert!(err.to_string().contains(message), "{escape}: {err}");
    }
}

#[test]
fn mistakes_in_expand_context_have_no_position_of_another_text() {
    let late = "\n\n{\"t\":{\"@id\":\"urn:t\",\"@protected\":true},\"C\":{\"@id\":\"urn:C\",\"@context\":{\"t\":\"urn:x\"}}}";
    let typed = "{\"@id\":\"urn:s\",\n\"@type\":\"C\"}";
    let at_redefinition = late.find("\"urn:x").unwrap() - 1;
    for (doc, context, at, message) in [
        (
            "{}",
            "{\n\n\n  \"@context\": { bad }\n}",
            (1, 1, 0),
            "invalid JSON: expected a string key: in expand_context at line 4, column 17"
                .to_string(),
        ),
        (
            "{}",
            "{\n\n\"a\":\"b\",\"b\":\"a\"}",
            (1, 1, 0),
            "cyclic IRI mapping: in expand_context at line 3, column 5".to_string(),
        ),
        // A scoped context is applied where the document needs it.
        (
            typed,
            late,
            (2, 9, typed.find("\"C\"").unwrap()),
            format!(
                "protected term redefinition: in expand_context at line 3, column {at_redefinition}"
            ),
        ),
        // After `expand_context`, a mistake of the document has its place there.
        (
            "{\n\"@context\":1}",
            late,
            (2, 12, 13),
            "invalid local context".to_string(),
        ),
    ] {
        let ld = Options {
            expand_context: Some(context.into()),
            ..Options::default()
        };
        let err = ld.parse_dataset(doc, None).unwrap_err();
        assert_eq!(err.rdf_position(), Some(at), "{err}");
        assert!(
            matches!(&err, Error::RdfSyntax { message: m, .. } if *m == message),
            "{err}"
        );
    }
    // The same definition is no redefinition, wherever it was read.
    let context = r#"{"t":{"@id":"urn:t","@protected":true,"@context":{"u":"urn:u"}}}"#;
    let ld = Options {
        expand_context: Some(context.into()),
        ..Options::default()
    };
    let doc = format!(r#"{{"@context":{context},"@id":"urn:s","t":{{"@id":"urn:o","u":1}}}}"#);
    assert_eq!(ld.parse_dataset(&doc, None).unwrap().quads().len(), 2);
}

#[test]
fn a_property_scope_can_remove_protection_only_in_its_own_branch() {
    let doc = r#"{"@context":{
        "t":{"@id":"urn:original","@protected":true},
        "p":{"@id":"urn:p","@context":{"t":"urn:local"}}
    },"@id":"urn:s","p":{"@context":null,"@id":"urn:o","urn:label":"here"},"t":"there"}"#;
    assert_eq!(
        dataset(doc).to_nquads(),
        "<urn:o> <urn:label> \"here\" .\n<urn:s> <urn:original> \"there\" .\n<urn:s> <urn:p> <urn:o> .\n"
    );
    let outside = doc.replace(r#""p":{"@context":null"#, r#""urn:other":{"@context":null"#);
    let error = rdf::parse_dataset(&outside, Format::JsonLd, None).unwrap_err();
    assert!(error.to_string().contains("invalid context nullification"));
}

#[test]
fn context_cycles_and_explosive_contexts_are_bounded() {
    let mut ld = Options::default();
    ld.contexts
        .insert("urn:a".into(), r#"{"@context":"urn:b"}"#.into());
    ld.contexts
        .insert("urn:b".into(), r#"{"@context":"urn:a"}"#.into());
    let err = ld
        .parse_dataset(r#"{"@context":"urn:a"}"#, None)
        .unwrap_err();
    assert!(err.to_string().contains("context overflow") && err.to_string().contains("urn:a"));
    for i in 0..20 {
        ld.contexts.insert(
            format!("urn:c{i}"),
            format!(r#"{{"@context":["urn:c{0}","urn:c{0}"]}}"#, i + 1),
        );
    }
    ld.contexts.insert(
        "urn:c20".into(),
        format!(r#"{{"@context":{{"term":"urn:{}"}}}}"#, "x".repeat(4096)),
    );
    assert!(matches!(
        ld.parse_dataset(r#"{"@context":"urn:c0"}"#, None),
        Err(Error::LimitExceeded(_))
    ));
    ld.context = Some("urn:c0".into());
    assert!(matches!(
        ld.write(&dataset("[]")),
        Err(Error::LimitExceeded(_))
    ));
    let repeat = format!(
        r#"{{"@context":{{"p":"urn:{}"}},"p":[{}1]}}"#,
        "p".repeat(8192),
        "1,".repeat(4000)
    );
    assert!(matches!(
        ld.parse_dataset(&repeat, None),
        Err(Error::LimitExceeded(_))
    ));
    let indexed = format!(
        r#"{{"@context":{{"@vocab":"urn:","p":{{"@container":"@index","@index":"key"}}}},"p":{{"{}":[{}{{}}]}}}}"#,
        "k".repeat(8192),
        "{},".repeat(4000)
    );
    assert!(matches!(
        ld.parse_dataset(&indexed, None),
        Err(Error::LimitExceeded(_))
    ));
}

#[test]
fn nested_terms_and_remote_contexts_share_a_bounded_stack() {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let mut ld = Options::default();
            for i in 0..21 {
                ld.contexts.insert(
                    format!("urn:c{i}"),
                    format!(r#"{{"@context":"urn:c{}"}}"#, i + 1),
                );
            }
            let terms = (0..36)
                .map(|i| format!(r#""x{i}":"x{}""#, i + 1))
                .collect::<Vec<_>>();
            ld.contexts.insert(
                "urn:c21".to_owned(),
                format!(r#"{{"@context":{{{}}}}}"#, terms.join(",")),
            );
            for (levels, start) in [(31, 0), (10, 8), (0, 21)] {
                let doc = format!(
                    r#"{}{{"@context":"urn:c{start}"}}{}"#,
                    "{\"urn:p\":".repeat(levels),
                    "}".repeat(levels)
                );
                let error = ld.parse_dataset(&doc, None).unwrap_err();
                assert!(error.to_string().contains("context overflow"), "{error}");
            }
            let doc = format!("{}1{}", "{\"urn:p\":".repeat(32), "}".repeat(32));
            assert_eq!(ld.parse_dataset(&doc, None).unwrap().len(), 32);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn nesting_and_term_dependencies_stop_before_the_stack_does() {
    for open in ["[", "{\"urn:p\":", "{\"@reverse\":"] {
        let deep = open.repeat(100_000);
        let error = rdf::parse_dataset(&deep, Format::JsonLd, None).unwrap_err();
        assert!(error.to_string().contains("nesting"), "{error}");
    }
    let deep = format!("{}1{}", "{\"urn:p\":".repeat(48), "}".repeat(48));
    assert!(
        rdf::parse_dataset(&deep, Format::JsonLd, None)
            .unwrap_err()
            .to_string()
            .contains("nesting")
    );
    let definitions: Vec<_> = (0..5000)
        .map(|i| format!(r#""a{i}":"a{}""#, i + 1))
        .collect();
    let doc = format!(r#"{{"@context":{{{}}}}}"#, definitions.join(","));
    assert!(
        rdf::parse_dataset(&doc, Format::JsonLd, None)
            .unwrap_err()
            .to_string()
            .contains("context overflow")
    );
}

#[test]
fn wide_reverse_maps_and_cancellation_do_not_leave_partial_imports() {
    let rows: Vec<_> = (0..4096)
        .map(|i| format!(r#"{{"@id":"urn:{i}"}}"#))
        .collect();
    let doc = format!(
        r#"{{"@id":"urn:target","@reverse":{{"urn:p":[{}]}}}}"#,
        rows.join(",")
    );
    let d = dataset(&doc);
    assert_eq!(d.len(), rows.len());
    assert!(
        d.quads()
            .iter()
            .all(|q| q.object().as_iri() == Some("urn:target"))
    );
    let mut g = Graph::new_multi(true);
    g.add_node("urn:pending").unwrap();
    let result = cancel::run_while(
        &[],
        Duration::ZERO,
        || false,
        || rdf::load_into(&mut g, &doc, Format::JsonLd, &ParseOptions::default()),
    );
    assert!(matches!(result, Err(Error::Cancelled { .. })));
    let after = g.commit("after");
    assert!(after.node_count() == 1 && after.has_node("urn:pending"));
}

#[test]
fn mutations_of_real_documents_and_random_input_do_not_panic() {
    let mut state: u32 = 0x1d3cc015;
    let mut next = |n: usize| {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        state as usize % n
    };
    let ld = Options {
        rdf_direction: Some(RdfDirection::CompoundLiteral),
        ..Options::default()
    };
    let alphabet = b"{}[],:.\\\"u@!?-+01efnt\n\r nulltrue";
    for sample in ["c038", "pr40", "li07", "js13", "di13", "e114", "pi06"] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "tests/data/w3c-jsonld/json-ld-api/toRdf/{sample}-in.jsonld"
        ));
        let seed = std::fs::read(path).unwrap();
        for i in 0..128 {
            let mut bytes = if i % 2 == 0 {
                seed.clone()
            } else {
                vec![b' '; next(256) + 1]
            };
            let edits = if i % 2 == 0 { next(6) + 1 } else { bytes.len() };
            for _ in 0..edits {
                let j = next(bytes.len());
                bytes[j] = alphabet[next(alphabet.len())];
            }
            if let Ok(text) = std::str::from_utf8(&bytes)
                && let Ok(data) = ld.parse_dataset(text, Some("https://example.org/"))
            {
                let _ = ld.write(&data);
            }
        }
    }
}

//! Unit tests of the RDF module, including the named tests of the mutation controls.

use super::*;

fn snap(doc: &str, format: Format) -> Snapshot {
    parse(doc, format, &ParseOptions::default(), "").unwrap()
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

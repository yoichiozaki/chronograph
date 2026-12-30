//! Unit tests of the ontology toolkit: every rule on a minimal example, class-level reasoning,
//! explanations, materialization and incremental reasoning against fresh reasoning.

use std::time::{Duration, Instant};

use super::reasoner::{RELATIONS, strings};
use super::*;
use std::collections::{BTreeMap, BTreeSet};

use crate::attrs::Value;
use crate::graph::{Graph, Snapshot};
use crate::rdf::mapping::edge_key;
use crate::rdf::{Graphs, RdfView};
use crate::tests::ONE_IN;

pub(crate) const EX: &str = "http://ex/";
const NNI: &str = "http://www.w3.org/2001/XMLSchema#nonNegativeInteger";

/// Expands the short names of the tests: `rdf:`, `rdfs:`, `owl:`, `xsd:` and `:` prefixes, also of
/// the datatype of a literal (`"1"^^xsd:int`), `0` and `1` for the cardinality literals; anything
/// else (`_:b`, `"lit"`) is a node ID.
pub(crate) fn id(t: &str) -> String {
    if let Some((lexical, datatype)) = t.split_once("^^")
        && !datatype.starts_with('<')
    {
        return format!("{lexical}^^<{}>", id(datatype));
    }
    let prefixes = [
        ("rdf:", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
        ("rdfs:", "http://www.w3.org/2000/01/rdf-schema#"),
        ("owl:", "http://www.w3.org/2002/07/owl#"),
        ("xsd:", "http://www.w3.org/2001/XMLSchema#"),
        ("skos:", "http://www.w3.org/2004/02/skos/core#"),
        (":", EX),
    ];
    for (p, ns) in prefixes {
        if let Some(local) = t.strip_prefix(p) {
            return format!("{ns}{local}");
        }
    }
    match t {
        "0" | "1" => format!("\"{t}\"^^<{NNI}>"),
        _ => t.to_string(),
    }
}

pub(crate) fn add(g: &mut Graph, s: &str, p: &str, o: &str) {
    let (s, p, o) = (id(s), id(p), id(o));
    for n in [&s, &o] {
        if !g.has_node(n) {
            g.add_node(n).unwrap();
        }
    }
    g.add_parallel_edge(&s, &o, Some(&p), 1, std::iter::empty::<(&str, Value)>())
        .unwrap();
}

/// Adds the RDF list `head = (items...)` with cells `head`, `head_1`, `head_2`, ...
pub(crate) fn add_list(g: &mut Graph, head: &str, items: &[&str]) {
    let cells: Vec<String> = (0..items.len())
        .map(|i| {
            if i == 0 {
                head.to_string()
            } else {
                format!("{head}_{i}")
            }
        })
        .collect();
    for (i, item) in items.iter().enumerate() {
        add(g, &cells[i], "rdf:first", item);
        let rest = cells.get(i + 1).map_or("rdf:nil", String::as_str);
        add(g, &cells[i], "rdf:rest", rest);
    }
}

pub(crate) fn snapshot(triples: &[(&str, &str, &str)], lists: &[(&str, &[&str])]) -> Snapshot {
    let mut g = Graph::new_multi(true);
    for (s, p, o) in triples {
        add(&mut g, s, p, o);
    }
    for (head, items) in lists {
        add_list(&mut g, head, items);
    }
    g.commit("")
}

fn reason(s: &Snapshot, profile: Profile) -> Reasoner {
    Reasoner::build(s, profile).unwrap()
}

fn holds(r: &Reasoner, (s, p, o): (&str, &str, &str)) -> bool {
    r.contains(&id(s), &id(p), &id(o))
}

/// What a minimal example must entail.
enum Expect {
    /// The triple, first derived by the rule.
    Triple(&'static str, &'static str, &'static str),
    /// The same for a triple with a literal as its subject, which is not reported.
    Generalized(&'static str, &'static str, &'static str),
    /// The inconsistency, with these terms.
    Clash(&'static [&'static str]),
}

struct Case {
    rule: &'static str,
    triples: &'static [(&'static str, &'static str, &'static str)],
    lists: &'static [(&'static str, &'static [&'static str])],
    expect: Expect,
}

const fn case(
    rule: &'static str,
    triples: &'static [(&'static str, &'static str, &'static str)],
    expect: Expect,
) -> Case {
    Case {
        rule,
        triples,
        lists: &[],
        expect,
    }
}

const fn list_case(
    rule: &'static str,
    triples: &'static [(&'static str, &'static str, &'static str)],
    lists: &'static [(&'static str, &'static [&'static str])],
    expect: Expect,
) -> Case {
    Case {
        rule,
        triples,
        lists,
        expect,
    }
}

use Expect::{Clash, Generalized, Triple};

const OWL_CASES: &[Case] = &[
    case(
        "eq-ref",
        &[(":a", ":p", ":b")],
        Triple(":a", "owl:sameAs", ":a"),
    ),
    case(
        "eq-ref",
        &[(":a", ":p", ":b")],
        Triple(":p", "owl:sameAs", ":p"),
    ),
    case(
        "eq-ref",
        &[(":a", ":p", ":b")],
        Triple(":b", "owl:sameAs", ":b"),
    ),
    case(
        "eq-sym",
        &[(":a", "owl:sameAs", ":b")],
        Triple(":b", "owl:sameAs", ":a"),
    ),
    case(
        "eq-trans",
        &[(":a", "owl:sameAs", ":b"), (":b", "owl:sameAs", ":c")],
        Triple(":a", "owl:sameAs", ":c"),
    ),
    case(
        "eq-rep-s",
        &[(":a", "owl:sameAs", ":b"), (":a", ":p", ":c")],
        Triple(":b", ":p", ":c"),
    ),
    case(
        "eq-rep-p",
        &[(":p", "owl:sameAs", ":q"), (":a", ":p", ":c")],
        Triple(":a", ":q", ":c"),
    ),
    case(
        "eq-rep-o",
        &[(":c", "owl:sameAs", ":d"), (":a", ":p", ":c")],
        Triple(":a", ":p", ":d"),
    ),
    case(
        "eq-diff1",
        &[
            (":a", "owl:sameAs", ":b"),
            (":a", "owl:differentFrom", ":b"),
        ],
        Clash(&[":a", ":b"]),
    ),
    case(
        "eq-diff1",
        &[
            (":p", "rdf:type", "owl:FunctionalProperty"),
            (":a", ":p", "\"1\"^^xsd:integer"),
            (":a", ":p", "\"2\"^^xsd:integer"),
        ],
        Clash(&["\"1\"^^xsd:integer", "\"2\"^^xsd:integer"]),
    ),
    list_case(
        "eq-diff2",
        &[
            (":x", "rdf:type", "owl:AllDifferent"),
            (":x", "owl:members", "_:m"),
            (":b", "owl:sameAs", ":c"),
        ],
        &[("_:m", &[":a", ":b", ":c"])],
        Clash(&[":x", ":b", ":c"]),
    ),
    list_case(
        "eq-diff3",
        &[
            (":x", "rdf:type", "owl:AllDifferent"),
            (":x", "owl:distinctMembers", "_:m"),
            (":a", "owl:sameAs", ":c"),
        ],
        &[("_:m", &[":a", ":b", ":c"])],
        Clash(&[":x", ":a", ":c"]),
    ),
    case(
        "prp-ap",
        &[],
        Triple("rdfs:label", "rdf:type", "owl:AnnotationProperty"),
    ),
    case(
        "prp-ap",
        &[],
        Triple("owl:incompatibleWith", "rdf:type", "owl:AnnotationProperty"),
    ),
    case(
        "prp-dom",
        &[(":p", "rdfs:domain", ":C"), (":a", ":p", ":b")],
        Triple(":a", "rdf:type", ":C"),
    ),
    case(
        "prp-rng",
        &[(":p", "rdfs:range", ":C"), (":a", ":p", ":b")],
        Triple(":b", "rdf:type", ":C"),
    ),
    case(
        "prp-fp",
        &[
            (":p", "rdf:type", "owl:FunctionalProperty"),
            (":a", ":p", ":b"),
            (":a", ":p", ":c"),
        ],
        Triple(":b", "owl:sameAs", ":c"),
    ),
    case(
        "prp-ifp",
        &[
            (":p", "rdf:type", "owl:InverseFunctionalProperty"),
            (":a", ":p", ":c"),
            (":b", ":p", ":c"),
        ],
        Triple(":a", "owl:sameAs", ":b"),
    ),
    case(
        "prp-irp",
        &[
            (":p", "rdf:type", "owl:IrreflexiveProperty"),
            (":a", ":p", ":a"),
        ],
        Clash(&[":a", ":p"]),
    ),
    case(
        "prp-symp",
        &[
            (":p", "rdf:type", "owl:SymmetricProperty"),
            (":a", ":p", ":b"),
        ],
        Triple(":b", ":p", ":a"),
    ),
    case(
        "prp-asyp",
        &[
            (":p", "rdf:type", "owl:AsymmetricProperty"),
            (":a", ":p", ":b"),
            (":b", ":p", ":a"),
        ],
        Clash(&[":a", ":p", ":b"]),
    ),
    case(
        "prp-trp",
        &[
            (":p", "rdf:type", "owl:TransitiveProperty"),
            (":a", ":p", ":b"),
            (":b", ":p", ":c"),
        ],
        Triple(":a", ":p", ":c"),
    ),
    case(
        "prp-spo1",
        &[(":p", "rdfs:subPropertyOf", ":q"), (":a", ":p", ":b")],
        Triple(":a", ":q", ":b"),
    ),
    list_case(
        "prp-spo2",
        &[
            (":p", "owl:propertyChainAxiom", "_:c"),
            (":a", ":q", ":b"),
            (":b", ":r", ":c"),
        ],
        &[("_:c", &[":q", ":r"])],
        Triple(":a", ":p", ":c"),
    ),
    case(
        "prp-eqp1",
        &[(":p", "owl:equivalentProperty", ":q"), (":a", ":p", ":b")],
        Triple(":a", ":q", ":b"),
    ),
    case(
        "prp-eqp2",
        &[(":p", "owl:equivalentProperty", ":q"), (":a", ":q", ":b")],
        Triple(":a", ":p", ":b"),
    ),
    case(
        "prp-pdw",
        &[
            (":p", "owl:propertyDisjointWith", ":q"),
            (":a", ":p", ":b"),
            (":a", ":q", ":b"),
        ],
        Clash(&[":a", ":p", ":q", ":b"]),
    ),
    list_case(
        "prp-adp",
        &[
            (":x", "rdf:type", "owl:AllDisjointProperties"),
            (":x", "owl:members", "_:m"),
            (":a", ":p", ":b"),
            (":a", ":r", ":b"),
        ],
        &[("_:m", &[":p", ":q", ":r"])],
        Clash(&[":a", ":p", ":r", ":b"]),
    ),
    case(
        "prp-inv1",
        &[(":p", "owl:inverseOf", ":q"), (":a", ":p", ":b")],
        Triple(":b", ":q", ":a"),
    ),
    case(
        "prp-inv2",
        &[(":p", "owl:inverseOf", ":q"), (":a", ":q", ":b")],
        Triple(":b", ":p", ":a"),
    ),
    list_case(
        "prp-key",
        &[
            (":C", "owl:hasKey", "_:k"),
            (":a", "rdf:type", ":C"),
            (":b", "rdf:type", ":C"),
            (":a", ":p", ":v"),
            (":b", ":p", ":v"),
            (":a", ":q", ":w"),
            (":b", ":q", ":w"),
        ],
        &[("_:k", &[":p", ":q"])],
        Triple(":a", "owl:sameAs", ":b"),
    ),
    case(
        "prp-npa1",
        &[
            (":x", "owl:sourceIndividual", ":a"),
            (":x", "owl:assertionProperty", ":p"),
            (":x", "owl:targetIndividual", ":b"),
            (":a", ":p", ":b"),
        ],
        Clash(&[":x", ":a", ":p", ":b"]),
    ),
    case(
        "prp-npa2",
        &[
            (":x", "owl:sourceIndividual", ":a"),
            (":x", "owl:assertionProperty", ":p"),
            (":x", "owl:targetValue", "\"v\""),
            (":a", ":p", "\"v\""),
        ],
        Clash(&[":x", ":a", ":p", "\"v\""]),
    ),
    case(
        "cls-thing",
        &[],
        Triple("owl:Thing", "rdf:type", "owl:Class"),
    ),
    case(
        "cls-nothing1",
        &[],
        Triple("owl:Nothing", "rdf:type", "owl:Class"),
    ),
    case(
        "cls-nothing2",
        &[(":a", "rdf:type", "owl:Nothing")],
        Clash(&[":a"]),
    ),
    list_case(
        "cls-int1",
        &[
            (":I", "owl:intersectionOf", "_:l"),
            (":x", "rdf:type", ":A"),
            (":x", "rdf:type", ":B"),
        ],
        &[("_:l", &[":A", ":B"])],
        Triple(":x", "rdf:type", ":I"),
    ),
    list_case(
        "cls-int2",
        &[
            (":I", "owl:intersectionOf", "_:l"),
            (":x", "rdf:type", ":I"),
        ],
        &[("_:l", &[":A", ":B"])],
        Triple(":x", "rdf:type", ":B"),
    ),
    list_case(
        "cls-uni",
        &[(":U", "owl:unionOf", "_:l"), (":x", "rdf:type", ":B")],
        &[("_:l", &[":A", ":B"])],
        Triple(":x", "rdf:type", ":U"),
    ),
    case(
        "cls-com",
        &[
            (":A", "owl:complementOf", ":B"),
            (":x", "rdf:type", ":A"),
            (":x", "rdf:type", ":B"),
        ],
        Clash(&[":x", ":A", ":B"]),
    ),
    case(
        "cls-svf1",
        &[
            (":R", "owl:someValuesFrom", ":C"),
            (":R", "owl:onProperty", ":p"),
            (":a", ":p", ":b"),
            (":b", "rdf:type", ":C"),
        ],
        Triple(":a", "rdf:type", ":R"),
    ),
    case(
        "cls-svf2",
        &[
            (":R", "owl:someValuesFrom", "owl:Thing"),
            (":R", "owl:onProperty", ":p"),
            (":a", ":p", ":b"),
        ],
        Triple(":a", "rdf:type", ":R"),
    ),
    case(
        "cls-avf",
        &[
            (":R", "owl:allValuesFrom", ":C"),
            (":R", "owl:onProperty", ":p"),
            (":a", "rdf:type", ":R"),
            (":a", ":p", ":b"),
        ],
        Triple(":b", "rdf:type", ":C"),
    ),
    case(
        "cls-hv1",
        &[
            (":R", "owl:hasValue", ":v"),
            (":R", "owl:onProperty", ":p"),
            (":a", "rdf:type", ":R"),
        ],
        Triple(":a", ":p", ":v"),
    ),
    case(
        "cls-hv2",
        &[
            (":R", "owl:hasValue", ":v"),
            (":R", "owl:onProperty", ":p"),
            (":a", ":p", ":v"),
        ],
        Triple(":a", "rdf:type", ":R"),
    ),
    case(
        "cls-maxc1",
        &[
            (":R", "owl:maxCardinality", "0"),
            (":R", "owl:onProperty", ":p"),
            (":a", "rdf:type", ":R"),
            (":a", ":p", ":b"),
        ],
        Clash(&[":a", ":R", ":p", ":b"]),
    ),
    case(
        "cls-maxc1",
        &[
            (":R", "owl:maxCardinality", "\"-00\"^^xsd:integer"),
            (":R", "owl:onProperty", ":p"),
            (":a", "rdf:type", ":R"),
            (":a", ":p", ":b"),
        ],
        Clash(&[":a", ":R", ":p", ":b"]),
    ),
    case(
        "cls-maxc2",
        &[
            (":R", "owl:maxCardinality", "\"1.0\"^^xsd:decimal"),
            (":R", "owl:onProperty", ":p"),
            (":a", "rdf:type", ":R"),
            (":a", ":p", ":b"),
            (":a", ":p", ":c"),
        ],
        Triple(":b", "owl:sameAs", ":c"),
    ),
    case(
        "cls-maxc2",
        &[
            (":R", "owl:maxCardinality", "1"),
            (":R", "owl:onProperty", ":p"),
            (":a", "rdf:type", ":R"),
            (":a", ":p", ":b"),
            (":a", ":p", ":c"),
        ],
        Triple(":b", "owl:sameAs", ":c"),
    ),
    case(
        "cls-maxqc1",
        &[
            (":R", "owl:maxQualifiedCardinality", "0"),
            (":R", "owl:onProperty", ":p"),
            (":R", "owl:onClass", ":C"),
            (":a", "rdf:type", ":R"),
            (":a", ":p", ":b"),
            (":b", "rdf:type", ":C"),
        ],
        Clash(&[":a", ":R", ":p", ":b"]),
    ),
    case(
        "cls-maxqc2",
        &[
            (":R", "owl:maxQualifiedCardinality", "0"),
            (":R", "owl:onProperty", ":p"),
            (":R", "owl:onClass", "owl:Thing"),
            (":a", "rdf:type", ":R"),
            (":a", ":p", ":b"),
        ],
        Clash(&[":a", ":R", ":p", ":b"]),
    ),
    case(
        "cls-maxqc3",
        &[
            (":R", "owl:maxQualifiedCardinality", "1"),
            (":R", "owl:onProperty", ":p"),
            (":R", "owl:onClass", ":C"),
            (":a", "rdf:type", ":R"),
            (":a", ":p", ":b"),
            (":a", ":p", ":c"),
            (":b", "rdf:type", ":C"),
            (":c", "rdf:type", ":C"),
        ],
        Triple(":b", "owl:sameAs", ":c"),
    ),
    case(
        "cls-maxqc4",
        &[
            (":R", "owl:maxQualifiedCardinality", "1"),
            (":R", "owl:onProperty", ":p"),
            (":R", "owl:onClass", "owl:Thing"),
            (":a", "rdf:type", ":R"),
            (":a", ":p", ":b"),
            (":a", ":p", ":c"),
        ],
        Triple(":b", "owl:sameAs", ":c"),
    ),
    list_case(
        "cls-oo",
        &[(":C", "owl:oneOf", "_:l")],
        &[("_:l", &[":a", ":b"])],
        Triple(":b", "rdf:type", ":C"),
    ),
    case(
        "cax-sco",
        &[(":A", "rdfs:subClassOf", ":B"), (":x", "rdf:type", ":A")],
        Triple(":x", "rdf:type", ":B"),
    ),
    case(
        "cax-eqc1",
        &[
            (":A", "owl:equivalentClass", ":B"),
            (":x", "rdf:type", ":A"),
        ],
        Triple(":x", "rdf:type", ":B"),
    ),
    case(
        "cax-eqc2",
        &[
            (":A", "owl:equivalentClass", ":B"),
            (":x", "rdf:type", ":B"),
        ],
        Triple(":x", "rdf:type", ":A"),
    ),
    case(
        "cax-dw",
        &[
            (":A", "owl:disjointWith", ":B"),
            (":x", "rdf:type", ":A"),
            (":x", "rdf:type", ":B"),
        ],
        Clash(&[":x", ":A", ":B"]),
    ),
    list_case(
        "cax-adc",
        &[
            (":x", "rdf:type", "owl:AllDisjointClasses"),
            (":x", "owl:members", "_:m"),
            (":z", "rdf:type", ":A"),
            (":z", "rdf:type", ":C"),
        ],
        &[("_:m", &[":A", ":B", ":C"])],
        Clash(&[":z", ":A", ":C"]),
    ),
    case(
        "dt-type1",
        &[],
        Triple("xsd:unsignedByte", "rdf:type", "rdfs:Datatype"),
    ),
    case(
        "dt-type1",
        &[],
        Triple("rdf:XMLLiteral", "rdf:type", "rdfs:Datatype"),
    ),
    case(
        "dt-type2",
        &[(":a", "owl:sameAs", "\"200.0\"^^xsd:decimal")],
        Triple(":a", "rdf:type", "xsd:unsignedByte"),
    ),
    case(
        "dt-type2",
        &[
            ("xsd:integer", "rdfs:subClassOf", ":C"),
            (":a", ":p", "\"200.0\"^^xsd:decimal"),
        ],
        Generalized("\"200.0\"^^xsd:decimal", "rdf:type", "xsd:integer"),
    ),
    case(
        "dt-eq",
        &[
            (":a", ":p", "\"01\"^^xsd:byte"),
            (":b", ":q", "\"1.0\"^^xsd:decimal"),
        ],
        Generalized("\"01\"^^xsd:byte", "owl:sameAs", "\"1.0\"^^xsd:decimal"),
    ),
    case(
        "dt-diff",
        &[
            (":a", "owl:sameAs", "\"1\"^^xsd:integer"),
            (":b", ":p", "\"1\"^^xsd:double"),
        ],
        Triple(":a", "owl:differentFrom", "\"1\"^^xsd:double"),
    ),
    case(
        "dt-not-type",
        &[
            (":p", "rdfs:range", "xsd:nonNegativeInteger"),
            (":a", ":p", "\"-1\"^^xsd:integer"),
        ],
        Clash(&["\"-1\"^^xsd:integer", "xsd:nonNegativeInteger"]),
    ),
    case(
        "dt-not-type",
        &[(":a", ":p", "\"one\"^^xsd:integer")],
        Clash(&["\"one\"^^xsd:integer", "xsd:integer"]),
    ),
    case(
        "scm-cls",
        &[(":C", "rdf:type", "owl:Class")],
        Triple(":C", "rdfs:subClassOf", ":C"),
    ),
    case(
        "scm-cls",
        &[(":C", "rdf:type", "owl:Class")],
        Triple(":C", "owl:equivalentClass", ":C"),
    ),
    case(
        "scm-cls",
        &[(":C", "rdf:type", "owl:Class")],
        Triple(":C", "rdfs:subClassOf", "owl:Thing"),
    ),
    case(
        "scm-cls",
        &[(":C", "rdf:type", "owl:Class")],
        Triple("owl:Nothing", "rdfs:subClassOf", ":C"),
    ),
    case(
        "scm-sco",
        &[
            (":A", "rdfs:subClassOf", ":B"),
            (":B", "rdfs:subClassOf", ":C"),
        ],
        Triple(":A", "rdfs:subClassOf", ":C"),
    ),
    case(
        "scm-eqc1",
        &[(":A", "owl:equivalentClass", ":B")],
        Triple(":B", "rdfs:subClassOf", ":A"),
    ),
    case(
        "scm-eqc2",
        &[
            (":A", "rdfs:subClassOf", ":B"),
            (":B", "rdfs:subClassOf", ":A"),
        ],
        Triple(":A", "owl:equivalentClass", ":B"),
    ),
    case(
        "scm-op",
        &[(":p", "rdf:type", "owl:ObjectProperty")],
        Triple(":p", "owl:equivalentProperty", ":p"),
    ),
    case(
        "scm-dp",
        &[(":p", "rdf:type", "owl:DatatypeProperty")],
        Triple(":p", "rdfs:subPropertyOf", ":p"),
    ),
    case(
        "scm-spo",
        &[
            (":p", "rdfs:subPropertyOf", ":q"),
            (":q", "rdfs:subPropertyOf", ":r"),
        ],
        Triple(":p", "rdfs:subPropertyOf", ":r"),
    ),
    case(
        "scm-eqp1",
        &[(":p", "owl:equivalentProperty", ":q")],
        Triple(":q", "rdfs:subPropertyOf", ":p"),
    ),
    case(
        "scm-eqp2",
        &[
            (":p", "rdfs:subPropertyOf", ":q"),
            (":q", "rdfs:subPropertyOf", ":p"),
        ],
        Triple(":p", "owl:equivalentProperty", ":q"),
    ),
    case(
        "scm-dom1",
        &[(":p", "rdfs:domain", ":A"), (":A", "rdfs:subClassOf", ":B")],
        Triple(":p", "rdfs:domain", ":B"),
    ),
    case(
        "scm-dom2",
        &[
            (":q", "rdfs:domain", ":C"),
            (":p", "rdfs:subPropertyOf", ":q"),
        ],
        Triple(":p", "rdfs:domain", ":C"),
    ),
    case(
        "scm-rng1",
        &[(":p", "rdfs:range", ":A"), (":A", "rdfs:subClassOf", ":B")],
        Triple(":p", "rdfs:range", ":B"),
    ),
    case(
        "scm-rng2",
        &[
            (":q", "rdfs:range", ":C"),
            (":p", "rdfs:subPropertyOf", ":q"),
        ],
        Triple(":p", "rdfs:range", ":C"),
    ),
    case(
        "scm-hv",
        &[
            (":C1", "owl:hasValue", ":i"),
            (":C1", "owl:onProperty", ":p1"),
            (":C2", "owl:hasValue", ":i"),
            (":C2", "owl:onProperty", ":p2"),
            (":p1", "rdfs:subPropertyOf", ":p2"),
        ],
        Triple(":C1", "rdfs:subClassOf", ":C2"),
    ),
    case(
        "scm-svf1",
        &[
            (":C1", "owl:someValuesFrom", ":Y1"),
            (":C1", "owl:onProperty", ":p"),
            (":C2", "owl:someValuesFrom", ":Y2"),
            (":C2", "owl:onProperty", ":p"),
            (":Y1", "rdfs:subClassOf", ":Y2"),
        ],
        Triple(":C1", "rdfs:subClassOf", ":C2"),
    ),
    case(
        "scm-svf2",
        &[
            (":C1", "owl:someValuesFrom", ":Y"),
            (":C1", "owl:onProperty", ":p1"),
            (":C2", "owl:someValuesFrom", ":Y"),
            (":C2", "owl:onProperty", ":p2"),
            (":p1", "rdfs:subPropertyOf", ":p2"),
        ],
        Triple(":C1", "rdfs:subClassOf", ":C2"),
    ),
    case(
        "scm-avf1",
        &[
            (":C1", "owl:allValuesFrom", ":Y1"),
            (":C1", "owl:onProperty", ":p"),
            (":C2", "owl:allValuesFrom", ":Y2"),
            (":C2", "owl:onProperty", ":p"),
            (":Y1", "rdfs:subClassOf", ":Y2"),
        ],
        Triple(":C1", "rdfs:subClassOf", ":C2"),
    ),
    case(
        "scm-avf2",
        &[
            (":C1", "owl:allValuesFrom", ":Y"),
            (":C1", "owl:onProperty", ":p1"),
            (":C2", "owl:allValuesFrom", ":Y"),
            (":C2", "owl:onProperty", ":p2"),
            (":p1", "rdfs:subPropertyOf", ":p2"),
        ],
        Triple(":C2", "rdfs:subClassOf", ":C1"),
    ),
    list_case(
        "scm-int",
        &[(":C", "owl:intersectionOf", "_:l")],
        &[("_:l", &[":A", ":B"])],
        Triple(":C", "rdfs:subClassOf", ":B"),
    ),
    list_case(
        "scm-uni",
        &[(":C", "owl:unionOf", "_:l")],
        &[("_:l", &[":A", ":B"])],
        Triple(":A", "rdfs:subClassOf", ":C"),
    ),
];

const RDFS_CASES: &[Case] = &[
    case(
        "rdfD2",
        &[(":a", ":p", ":b")],
        Triple(":p", "rdf:type", "rdf:Property"),
    ),
    case(
        "rdfs2",
        &[(":p", "rdfs:domain", ":C"), (":a", ":p", ":b")],
        Triple(":a", "rdf:type", ":C"),
    ),
    case(
        "rdfs3",
        &[(":p", "rdfs:range", ":C"), (":a", ":p", ":b")],
        Triple(":b", "rdf:type", ":C"),
    ),
    case(
        "rdfs4a",
        &[(":a", ":p", ":b")],
        Triple(":a", "rdf:type", "rdfs:Resource"),
    ),
    case(
        "rdfs4b",
        &[(":a", ":p", ":b")],
        Triple(":b", "rdf:type", "rdfs:Resource"),
    ),
    case(
        "rdfs5",
        &[
            (":p", "rdfs:subPropertyOf", ":q"),
            (":q", "rdfs:subPropertyOf", ":r"),
        ],
        Triple(":p", "rdfs:subPropertyOf", ":r"),
    ),
    case(
        "rdfs6",
        &[(":p", "rdf:type", "rdf:Property")],
        Triple(":p", "rdfs:subPropertyOf", ":p"),
    ),
    case(
        "rdfs7",
        &[(":p", "rdfs:subPropertyOf", ":q"), (":a", ":p", ":b")],
        Triple(":a", ":q", ":b"),
    ),
    case(
        "rdfs8",
        &[(":C", "rdf:type", "rdfs:Class")],
        Triple(":C", "rdfs:subClassOf", "rdfs:Resource"),
    ),
    case(
        "rdfs9",
        &[(":A", "rdfs:subClassOf", ":B"), (":x", "rdf:type", ":A")],
        Triple(":x", "rdf:type", ":B"),
    ),
    case(
        "rdfs10",
        &[(":C", "rdf:type", "rdfs:Class")],
        Triple(":C", "rdfs:subClassOf", ":C"),
    ),
    case(
        "rdfs11",
        &[
            (":A", "rdfs:subClassOf", ":B"),
            (":B", "rdfs:subClassOf", ":C"),
        ],
        Triple(":A", "rdfs:subClassOf", ":C"),
    ),
    case(
        "rdfs12",
        &[(":p", "rdf:type", "rdfs:ContainerMembershipProperty")],
        Triple(":p", "rdfs:subPropertyOf", "rdfs:member"),
    ),
    case(
        "rdfs13",
        &[(":D", "rdf:type", "rdfs:Datatype")],
        Triple(":D", "rdfs:subClassOf", "rdfs:Literal"),
    ),
];

fn check_cases(profile: Profile, cases: &[Case]) {
    let mut covered: Vec<&str> = Vec::new();
    for c in cases {
        let s = snapshot(c.triples, c.lists);
        let r = reason(&s, profile);
        match &c.expect {
            Triple(a, b, d) | Generalized(a, b, d) => {
                let (s1, p1, o1) = (id(a), id(b), id(d));
                assert_eq!(
                    r.contains(&s1, &p1, &o1),
                    matches!(c.expect, Triple(..)),
                    "{}: ({a} {b} {d})",
                    c.rule
                );
                let public = r.explain(&s1, &p1, &o1).unwrap();
                let steps = if matches!(c.expect, Generalized(..)) {
                    assert!(public.is_none());
                    r.explain_generalized(&s1, &p1, &o1).unwrap().unwrap()
                } else {
                    public.unwrap()
                };
                check_explanation(&r, &steps);
                assert_eq!(
                    steps[0].rule.as_deref(),
                    Some(c.rule),
                    "{}: {steps:?}",
                    c.rule
                );
                assert_ne!(steps[0].kind, ExplanationKind::Asserted, "{}", c.rule);
            }
            Clash(terms) => {
                let want = Inconsistency {
                    rule: c.rule.to_string(),
                    terms: terms.iter().map(|t| id(t)).collect(),
                };
                let found = r.inconsistencies();
                assert!(found.contains(&want), "{}: {found:?}", c.rule);
                let steps = r.explain_inconsistency(&want).unwrap().unwrap();
                check_explanation(&r, &steps);
                assert_eq!(steps[0].rule.as_deref(), Some(c.rule));
            }
        }
        covered.push(c.rule);
    }
    for info in rule_table(profile) {
        if info.covered && info.table != RuleTable::ClassLevel {
            assert!(
                covered.contains(&info.name),
                "{} has no minimal example",
                info.name
            );
        }
    }
}

#[test]
fn owl_rl_rules_derive_their_conclusions_on_minimal_examples() {
    check_cases(Profile::OwlRl, OWL_CASES);
}

#[test]
fn rdfs_rules_derive_their_conclusions_on_minimal_examples() {
    check_cases(Profile::Rdfs, RDFS_CASES);
}

#[test]
fn rules_without_their_premises_derive_nothing() {
    // A key on two properties that agree on one only.
    let s = snapshot(
        &[
            (":C", "owl:hasKey", "_:k"),
            (":a", "rdf:type", ":C"),
            (":b", "rdf:type", ":C"),
            (":a", ":p", ":v"),
            (":b", ":p", ":v"),
            (":a", ":q", ":w"),
            (":b", ":q", ":z"),
        ],
        &[("_:k", &[":p", ":q"])],
    );
    let r = reason(&s, Profile::OwlRl);
    assert!(!holds(&r, (":a", "owl:sameAs", ":b")));
    // A list that does not end in rdf:nil is not a LIST: no member is a conjunct.
    let mut g = Graph::new_multi(true);
    add(&mut g, ":I", "owl:intersectionOf", "_:l");
    add(&mut g, "_:l", "rdf:first", ":A");
    add(&mut g, ":x", "rdf:type", ":I");
    let r = reason(&g.commit(""), Profile::OwlRl);
    assert!(!holds(&r, (":x", "rdf:type", ":A")));
    // AllDifferent members at different positions only: a list of one member never clashes.
    let s = snapshot(
        &[
            (":x", "rdf:type", "owl:AllDifferent"),
            (":x", "owl:members", "_:m"),
        ],
        &[("_:m", &[":a"])],
    );
    assert!(reason(&s, Profile::OwlRl).inconsistencies().is_empty());
    // A number of another value space, another number and an ill-typed one are no cardinality 0.
    for n in [
        "\"0\"^^xsd:double",
        "\"0.5\"^^xsd:decimal",
        "\"0.0\"^^xsd:integer",
        "\"0\"",
    ] {
        let s = snapshot(
            &[
                (":R", "owl:maxCardinality", n),
                (":R", "owl:onProperty", ":p"),
                (":a", "rdf:type", ":R"),
                (":a", ":p", ":b"),
            ],
            &[],
        );
        let clashes = reason(&s, Profile::OwlRl).inconsistencies();
        assert!(
            clashes.iter().all(|i| i.rule == "dt-not-type"),
            "{n}: {clashes:?}"
        );
    }
}

#[test]
fn rdfs_reasoning_leaves_out_datatypes_and_axiomatic_triples() {
    let s = snapshot(
        &[
            (":a", ":p", "\"1\"^^xsd:integer"),
            (":a", ":p", "\"one\"^^xsd:integer"),
        ],
        &[],
    );
    let r = reason(&s, Profile::Rdfs);
    // No literal is typed, no datatype is typed rdfs:Datatype, and no triple has a literal
    // subject.
    for (subject, p, o) in r.triples() {
        assert!(!subject.starts_with('"'), "{subject} {p} {o}");
        assert!(!o.starts_with(&id("xsd:")), "{subject} {p} {o}");
        assert_ne!(o, id("rdfs:Datatype"));
    }
    assert!(r.inconsistencies().is_empty());
    // An axiomatic triple of RDFS is not added, while rdfD2 types the predicates in use.
    assert!(!holds(&r, ("rdfs:subClassOf", "rdfs:domain", "rdfs:Class")));
    assert!(holds(&r, ("rdf:type", "rdf:type", "rdf:Property")));
}

/// The examples of the OWL 2 Structural Specification on data values (sections 4.1, 4.2 and 4.7)
/// that the value space of `rdf::xsd` covers: each ontology is inconsistent there.
#[test]
fn data_values_follow_the_examples_of_owl_2() {
    let functional = |a: &str, b: &str| {
        let kind = ("rdf:type", "owl:FunctionalProperty");
        let s = snapshot(
            &[(":p", kind.0, kind.1), (":m", ":p", a), (":m", ":p", b)],
            &[],
        );
        reason(&s, Profile::OwlRl).inconsistencies()
    };
    for (a, b) in [
        ("\"+0\"^^xsd:float", "\"-0\"^^xsd:float"),
        (
            "\"1956-06-25T04:00:00-05:00\"^^xsd:dateTime",
            "\"1956-06-25T10:00:00+01:00\"^^xsd:dateTime",
        ),
    ] {
        let clash = |x: &str, y: &str| Inconsistency::new("eq-diff1", vec![id(x), id(y)]);
        assert_eq!(functional(a, b), [clash(a, b), clash(b, a)]);
    }
    let same = "\"1956-06-25T04:00:00.0-05:00\"^^xsd:dateTime";
    assert_eq!(
        functional(same, "\"1956-06-25T04:00:00-05:00\"^^xsd:dateTimeStamp"),
        []
    );
    let s = snapshot(
        &[
            (":hasAge", "rdfs:range", "xsd:integer"),
            (":Meg", ":hasAge", "\"17\"^^xsd:double"),
            (":Joe", ":hasAge", "\"17.0\"^^xsd:decimal"),
        ],
        &[],
    );
    let found = reason(&s, Profile::OwlRl).inconsistencies();
    let terms = vec![id("\"17\"^^xsd:double"), id("xsd:integer")];
    assert_eq!(found, [Inconsistency::new("dt-not-type", terms)]);
}

#[test]
fn literals_of_equal_value_are_the_same() {
    let s = snapshot(
        &[
            (":a", ":p", "\"1\"^^xsd:integer"),
            (":b", ":p", "\"01.0\"^^xsd:decimal"),
            (":p", "rdf:type", "owl:InverseFunctionalProperty"),
            (":R", "owl:hasValue", "\"+1\"^^xsd:byte"),
            (":R", "owl:onProperty", ":p"),
            (":S", "owl:someValuesFrom", "xsd:short"),
            (":S", "owl:onProperty", ":p"),
            (":c", ":p", "\"1\"^^xsd:double"),
        ],
        &[],
    );
    let r = reason(&s, Profile::OwlRl);
    assert!(holds(&r, (":a", ":p", "\"01.0\"^^xsd:decimal")));
    assert!(holds(&r, (":a", "owl:sameAs", ":b")));
    assert!(holds(&r, (":b", "rdf:type", ":R")) && holds(&r, (":b", "rdf:type", ":S")));
    assert!(!holds(&r, (":a", "owl:sameAs", ":c")) && !holds(&r, (":c", "rdf:type", ":S")));
    // The canonical literal is only a name of the value: nothing is said about it.
    let decimal = id("\"1\"^^xsd:decimal");
    assert!(r.triples().iter().all(|(_, _, o)| *o != decimal));
}

#[test]
fn literals_with_the_datatype_of_plain_literals_have_their_values() {
    let s = snapshot(
        &[
            (":one", "rdf:type", "owl:FunctionalProperty"),
            (":of", "rdf:type", "owl:InverseFunctionalProperty"),
            (":number", "rdfs:range", "xsd:integer"),
            (":a", ":one", "\"hello\""),
            (":a", ":one", "\"hello@\"^^rdf:PlainLiteral"),
            (":b", ":one", "\"bye\""),
            (":b", ":one", "\"bye@en\"^^rdf:PlainLiteral"),
            (":c", ":of", "\"thanks\"@en"),
            (":d", ":of", "\"thanks@EN\"^^rdf:PlainLiteral"),
            (":e", ":number", "\"1@\"^^rdf:PlainLiteral"),
            (":f", ":p", "\"no sign\"^^rdf:PlainLiteral"),
        ],
        &[],
    );
    let r = reason(&s, Profile::OwlRl);
    assert!(holds(&r, (":c", "owl:sameAs", ":d")));
    let clash = |rule, a: &str, b: &str| Inconsistency::new(rule, vec![id(a), id(b)]);
    let plain = |lexical: &str| format!("\"{lexical}\"^^rdf:PlainLiteral");
    let expected = [
        clash("dt-not-type", &plain("1@"), "xsd:integer"),
        clash("dt-not-type", &plain("no sign"), "rdf:PlainLiteral"),
        clash("eq-diff1", "\"bye\"", &plain("bye@en")),
        clash("eq-diff1", &plain("bye@en"), "\"bye\""),
    ];
    assert_eq!(r.inconsistencies(), expected);
}

/// Table 8 to the letter: every type of every literal, and a triple for every pair of literals with
/// different values. `None` for an ontology whose contradictions make most terms the same, which
/// entails nearly every triple.
fn to_the_letter(s: &Snapshot) -> Option<Datalog> {
    let program = rules::program(Profile::OwlRl, false).text;
    let kept = program.lines().filter(|c| !c.starts_with("typed("));
    let letter = [
        "typed(D) :- datatype(D).",
        "t(X, owl:differentFrom, Y) :- literal(X, V), literal(Y, W), V != W.",
    ];
    let text: Vec<&str> = kept.chain(letter).collect();
    let options = DatalogOptions::new().with_max_facts(12_000);
    match Datalog::build_on(
        s,
        &Graphs::default(),
        compile_rules(&text.join("\n")).unwrap(),
        options,
    ) {
        Err(crate::Error::LimitExceeded(_)) => None,
        built => Some(built.unwrap()),
    }
}

/// The reasoner has the triples and the inconsistencies of the rules to the letter. Once two different
/// literals are the same, everything follows about them; what the letter then says about one of them
/// and a datatype, or about two with one value, is not listed. Returns how often that was so.
fn assert_like_the_letter(r: &Reasoner, letter: &Datalog, what: &str) -> usize {
    let facts = |index: &Datalog, name: &str| -> BTreeSet<Vec<String>> {
        let facts = index.relation(name).unwrap();
        facts.iter().map(|f| strings(f)).collect()
    };
    let rdf = |f: &Vec<String>| is_iri(&f[1]) && (is_iri(&f[0]) || f[0].starts_with("_:"));
    let letters: BTreeSet<_> = facts(letter, "t").into_iter().filter(rdf).collect();
    let ours = r.triples().into_iter().map(|(s, p, o)| vec![s, p, o]);
    let ours: BTreeSet<_> = ours.collect();
    let missing: Vec<_> = letters.difference(&ours).collect();
    assert!(
        missing.is_empty() && ours.len() == letters.len(),
        "{what}: {missing:?}"
    );
    for name in ["class", "ptype", "pval", "unsat"] {
        assert_eq!(
            facts(r.datalog(), name),
            facts(letter, name),
            "{what}: {name}"
        );
    }
    let (found, all) = (
        facts(r.datalog(), "inconsistent"),
        facts(letter, "inconsistent"),
    );
    assert!(found.is_subset(&all), "{what}");
    let values = facts(letter, "literal");
    let values: BTreeMap<_, _> = values.iter().map(|f| (&f[0], &f[1])).collect();
    for extra in all.difference(&found) {
        let literal = &extra[1];
        let other = match &*extra[0] {
            "dt-not-type" => literal,
            "eq-diff1" => &extra[2],
            "prp-pdw" => &extra[4],
            _ => panic!("{what}: {extra:?}"),
        };
        // (A literal of an unknown datatype has no value.)
        let [value, other] = [literal, other].map(|x| values.get(x));
        assert!(
            value == other || value.is_none() || other.is_none(),
            "{what}: {extra:?}"
        );
        let known = found.iter().any(|f| {
            let same = [literal, &id("owl:sameAs"), &f[1]].map(|t| Term::from(t.as_str()));
            f[0] == "eq-diff1" && f[1].starts_with('"') && letter.contains("t", &same).unwrap()
        });
        assert!(known && literal.starts_with('"'), "{what}: {extra:?}");
    }
    all.len() - found.len()
}

#[test]
fn another_name_of_a_datatype_can_read_literal_types() {
    let one = "\"1\"^^xsd:integer";
    let s = snapshot(
        &[
            (":a", ":p", one),
            ("xsd:integer", "owl:sameAs", "owl:Class"),
        ],
        &[],
    );
    let r = reason(&s, Profile::OwlRl);
    assert_like_the_letter(&r, &to_the_letter(&s).unwrap(), "datatype alias");
    assert!(holds(&r, ("owl:Nothing", "rdfs:subClassOf", one)));
}

#[test]
fn what_is_left_out_of_the_datatype_rules_makes_no_difference() {
    let (mut compared, mut smaller, mut clashes, mut repeated) = (0, 0, 0, 0);
    let mut uses = 0;
    for seed in 0..80 / ONE_IN as u64 {
        let mut g = random_ontology(500 + seed, 25).branch();
        let mut rng = Rng::new(seed);
        if seed % 2 == 0 {
            // A functional property with two values, often different literals.
            put(&mut g, &id(":p0"), RDF_TYPE, &id("owl:FunctionalProperty"));
        } else {
            // A chain from a property with values, and more triples of this kind.
            let second = [":p1", "owl:differentFrom"][usize::from(seed % 4 == 1)];
            add_list(&mut g, "_:chain", &[":p0", second]);
            put(&mut g, &id(":p2"), &id("owl:propertyChainAxiom"), "_:chain");
        }
        for _ in 0..rng.below(4) {
            let (s, p, o) = random_use(&mut rng);
            uses += usize::from(s == "owl:differentFrom" || o == "owl:differentFrom");
            put(&mut g, &id(&s), &id(&p), &id(&o));
        }
        for _ in 0..2 {
            let value = LITERALS[rng.below(LITERALS.len() as u64) as usize];
            put(&mut g, &id(":i0"), &id(":p0"), &id(value));
        }
        let s = g.commit("");
        let Some(letter) = to_the_letter(&s) else {
            continue;
        };
        compared += 1;
        let r = reason(&s, Profile::OwlRl);
        smaller += usize::from(r.fact_count() < letter.fact_count());
        repeated += assert_like_the_letter(&r, &letter, &format!("seed {seed}"));
        clashes += r.inconsistencies().len();
    }
    let counts = [compared, smaller, clashes, repeated, uses];
    assert!(
        compared > 60 / ONE_IN && counts.iter().all(|n| *n > 20 / ONE_IN),
        "{counts:?}"
    );
}

/// The type of a literal is no RDF, but what triples about `rdf:type` make of it can be.
#[test]
fn triples_about_rdf_type_read_the_types_of_literals() {
    type Triple = (&'static str, &'static str, &'static str);
    /// Axioms, and what they say about a datatype that has the value.
    type Case = (&'static [Triple], fn(&'static str) -> Triple);
    const SHORT: &str = "\"300\"^^xsd:short";
    let cases: [Case; 4] = [
        (&[("rdf:type", "rdfs:range", ":Kind")], |d| {
            (d, "rdf:type", ":Kind")
        }),
        (&[(":kinds", "owl:propertyChainAxiom", "_:chain")], |d| {
            (":a", ":kinds", d)
        }),
        // The datatypes have types of their own, so these say something about them as well.
        (
            &[
                ("rdf:type", "rdfs:subPropertyOf", ":isA"),
                (":isA", "owl:inverseOf", ":has"),
            ],
            |d| (d, ":has", SHORT),
        ),
        (&[(":has", "owl:inverseOf", "rdf:type")], |d| {
            (d, ":has", SHORT)
        }),
    ];
    for (axioms, about) in cases {
        let mut triples = axioms.to_vec();
        triples.push((":a", ":p", SHORT));
        let chain: &[&str] = &[":p", "rdf:type"];
        let lists = [("_:chain", chain)];
        let used = axioms.iter().any(|(_, _, o)| *o == "_:chain");
        let s = snapshot(&triples, &lists[..usize::from(used)]);
        let r = reason(&s, Profile::OwlRl);
        for (datatype, value) in [
            ("xsd:short", true),
            ("xsd:nonNegativeInteger", true),
            ("xsd:decimal", true),
            ("rdfs:Literal", true),
            ("xsd:byte", false),
            ("xsd:double", false),
        ] {
            let said = holds(&r, about(datatype));
            assert_eq!(said, value, "{axioms:?}: {datatype}");
        }
        let letter = to_the_letter(&s).expect("a small ontology");
        let facts = letter.relation("t").unwrap();
        let rdf = |f: &Vec<String>| is_iri(&f[1]) && (is_iri(&f[0]) || f[0].starts_with("_:"));
        let letters: BTreeSet<Vec<String>> = facts.iter().map(|f| strings(f)).filter(rdf).collect();
        let ours = r.triples().into_iter().map(|(s, p, o)| vec![s, p, o]);
        assert_eq!(ours.collect::<BTreeSet<_>>(), letters, "{axioms:?}");
    }
}

/// That two literals differ is no RDF either, but axioms can use `owl:differentFrom` like any other
/// property.
#[test]
fn axioms_about_different_from_read_the_pairs_of_literals() {
    type Triple = (&'static str, &'static str, &'static str);
    const DIFFERENT: &str = "owl:differentFrom";
    const TWO: &str = "\"2\"^^xsd:integer";
    const CHAIN: Triple = (":unlike", "owl:propertyChainAxiom", "_:chain");
    // Two values of a property that has one: they are the same, and they differ.
    const CLASH: [Triple; 2] = [
        (":p", "rdf:type", "owl:FunctionalProperty"),
        (":s", ":p", TWO),
    ];
    let some = |more: &[Triple]| {
        let some = [
            (":S", "owl:onProperty", ":p"),
            (":S", "owl:someValuesFrom", ":D"),
        ];
        [&some, more].concat()
    };
    // Every integer has the value 2 for :q.
    let two = |more: Triple| {
        let two = [
            ("xsd:integer", "rdfs:subClassOf", ":R"),
            (":R", "owl:onProperty", ":q"),
            (":R", "owl:hasValue", TWO),
        ];
        [&two[..], &[more]].concat()
    };
    let unlike = Ok((":s", ":unlike", TWO));
    let member = Ok((":s", "rdf:type", ":S"));
    // Axioms, the second member of the chain, and what they say about :s, whose value is 1, or the rule
    // that they contradict.
    let cases: Vec<(Vec<Triple>, &str, Result<Triple, &str>)> = vec![
        (vec![CHAIN], DIFFERENT, unlike),
        (
            vec![CHAIN, (DIFFERENT, "rdfs:subPropertyOf", ":q")],
            ":q",
            unlike,
        ),
        (
            vec![CHAIN, (DIFFERENT, "owl:equivalentProperty", ":q")],
            ":q",
            unlike,
        ),
        (
            vec![CHAIN, (":q", "owl:equivalentProperty", DIFFERENT)],
            ":q",
            unlike,
        ),
        (
            vec![CHAIN, (":q", "owl:inverseOf", DIFFERENT)],
            ":q",
            unlike,
        ),
        (
            vec![CHAIN, (DIFFERENT, "owl:inverseOf", ":q")],
            ":q",
            unlike,
        ),
        (vec![CHAIN, (":q", "owl:sameAs", DIFFERENT)], ":q", unlike),
        (
            some(&[
                (":D", "owl:onProperty", DIFFERENT),
                (":D", "owl:hasValue", TWO),
            ]),
            "",
            member,
        ),
        (some(&[(DIFFERENT, "rdfs:domain", ":D")]), "", member),
        (some(&[(DIFFERENT, "rdfs:range", ":D")]), "", member),
        // One text differs from both numbers, so the numbers are one.
        (
            vec![(DIFFERENT, "rdf:type", "owl:FunctionalProperty")],
            "",
            Ok((":s", ":p", TWO)),
        ),
        (
            vec![(DIFFERENT, "rdf:type", "owl:InverseFunctionalProperty")],
            "",
            Ok((":s", ":p", TWO)),
        ),
        (
            vec![(DIFFERENT, "rdf:type", "owl:AsymmetricProperty")],
            "",
            Err("prp-asyp"),
        ),
        (
            vec![(DIFFERENT, "rdf:type", "owl:TransitiveProperty")],
            "",
            Err("eq-diff1"),
        ),
        (
            [
                &CLASH[..],
                &[(DIFFERENT, "rdf:type", "owl:IrreflexiveProperty")],
            ]
            .concat(),
            "",
            Err("prp-irp"),
        ),
        (
            [
                &CLASH[..],
                &[(DIFFERENT, "owl:propertyDisjointWith", "owl:sameAs")],
            ]
            .concat(),
            "",
            Err("prp-pdw"),
        ),
        (
            [
                &CLASH[..],
                &[("owl:sameAs", "owl:propertyDisjointWith", DIFFERENT)],
            ]
            .concat(),
            "",
            Err("prp-pdw"),
        ),
        (
            two((":q", "owl:propertyDisjointWith", DIFFERENT)),
            "",
            Err("prp-pdw"),
        ),
        (
            two((DIFFERENT, "owl:propertyDisjointWith", ":q")),
            "",
            Err("prp-pdw"),
        ),
        (
            vec![(DIFFERENT, "owl:propertyDisjointWith", DIFFERENT)],
            "",
            Err("prp-pdw"),
        ),
        (
            vec![
                ("_:not", "owl:sourceIndividual", TWO),
                ("_:not", "owl:assertionProperty", DIFFERENT),
                ("_:not", "owl:targetValue", "\"text\""),
            ],
            "",
            Err("prp-npa2"),
        ),
    ];
    for (axioms, second, expected) in cases {
        let mut triples = axioms.clone();
        triples.extend([
            (":s", ":p", "\"1\"^^xsd:integer"),
            (":same", ":p", "\"01.0\"^^xsd:decimal"),
            (":t", ":p", TWO),
            (":u", ":p2", "\"text\""),
        ]);
        let chain: &[&str] = &[":p", second];
        let lists = [("_:chain", chain)];
        let s = snapshot(&triples, &lists[..usize::from(!second.is_empty())]);
        let what = format!("{axioms:?}");
        let r = reason(&s, Profile::OwlRl);
        let steps = match expected {
            Ok((s, p, o)) => r.explain(&id(s), &id(p), &id(o)),
            Err(rule) => {
                let found = r.inconsistencies();
                let i = found.iter().find(|i| i.rule == rule).expect(&what);
                r.explain_inconsistency(i)
            }
        };
        check_explanation(&r, &steps.unwrap().expect(&what));
        assert_like_the_letter(&r, &to_the_letter(&s).unwrap(), &what);
        // The pairs come and go with the axioms that use them.
        let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
        let mut follower = Reasoner::build_with(&s, Profile::OwlRl, options).unwrap();
        let mut tip = s;
        for back in [false, true] {
            for (s, p, o) in &axioms {
                let [s, p, o] = [*s, *p, *o].map(id);
                let mut g = tip.branch();
                if back {
                    assert!(put(&mut g, &s, &p, &o));
                } else {
                    g.remove_parallel_edge(&s, &o, &p).unwrap();
                }
                tip = g.commit("step");
                follower = follower.at(&tip).unwrap();
                assert_eq!(follower.mode(), UpdateMode::Incremental);
                let fresh = reason(&tip, Profile::OwlRl);
                assert_same(&follower, &fresh, &format!("{what}: {s} {p} {o} {back}"));
            }
        }
    }
}

/// Another name of `owl:differentFrom` can be one that rules read, and stands in what they report.
#[test]
fn other_names_of_different_from_have_the_pairs_of_literals() {
    type Triple = (&'static str, &'static str, &'static str);
    const DIFFERENT: &str = "owl:differentFrom";
    const SAME: &str = "owl:sameAs";
    const ONE: &str = "\"1\"^^xsd:integer";
    const TWO: &str = "\"2\"^^xsd:integer";
    const DISJOINT: &str = "owl:propertyDisjointWith";
    const IRREFLEXIVE: Triple = (DIFFERENT, "rdf:type", "owl:IrreflexiveProperty");
    // Two values of a property that has one: they are the same, and they differ.
    const CLASH: [Triple; 2] = [
        (":one", "rdf:type", "owl:FunctionalProperty"),
        (":s", ":one", TWO),
    ];
    // Axioms, triples that they entail, and inconsistencies.
    type Case<'a> = (
        Vec<Triple>,
        &'a [Triple],
        &'a [(&'static str, &'a [&'a str])],
    );
    let cases: [Case; 6] = [
        (
            vec![(DIFFERENT, SAME, SAME)],
            &[(":s", ":one", TWO), (":t", ":p", ONE)],
            &[("eq-diff1", &[ONE, TWO])],
        ),
        (
            vec![(SAME, SAME, DIFFERENT)],
            &[(":s", ":one", TWO), (":t", ":p", ONE)],
            &[("eq-diff1", &[ONE, TWO])],
        ),
        (
            vec![
                (DIFFERENT, SAME, "rdfs:subClassOf"),
                (":s", "rdf:type", ONE),
            ],
            &[(":s", "rdf:type", TWO)],
            &[],
        ),
        (
            [&CLASH[..], &[IRREFLEXIVE, (DIFFERENT, SAME, ":q")]].concat(),
            &[],
            &[("prp-irp", &[ONE, ":q"]), ("prp-irp", &[TWO, DIFFERENT])],
        ),
        (
            [
                &CLASH[..],
                &[(DIFFERENT, DISJOINT, SAME), (DIFFERENT, SAME, ":q")],
            ]
            .concat(),
            &[],
            &[("prp-pdw", &[ONE, ":q", SAME, TWO])],
        ),
        (
            [
                &CLASH[..],
                &[(SAME, DISJOINT, DIFFERENT), (SAME, SAME, ":q")],
            ]
            .concat(),
            &[],
            &[("prp-pdw", &[ONE, ":q", DIFFERENT, TWO])],
        ),
    ];
    for (axioms, entailed, found) in cases {
        let what = format!("{axioms:?}");
        let mut triples = axioms.clone();
        triples.extend([(":s", ":one", ONE), (":t", ":p", TWO)]);
        let s = snapshot(&triples, &[]);
        let r = reason(&s, Profile::OwlRl);
        for triple in entailed {
            assert!(holds(&r, *triple), "{what}: {triple:?}");
        }
        for (rule, terms) in found {
            let terms = terms.iter().map(|t| id(t)).collect();
            let i = Inconsistency::new(*rule, terms);
            assert!(r.inconsistencies().contains(&i), "{what}: {i:?}");
        }
        assert_like_the_letter(&r, &to_the_letter(&s).unwrap(), &what);
        // Without an axiom most of the closure can go, so a step may be a rebuild.
        let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
        let follower = Reasoner::build_with(&s, Profile::OwlRl, options).unwrap();
        for (from, p, o) in &axioms {
            let mut g = s.branch();
            g.remove_parallel_edge(&id(from), &id(o), &id(p)).unwrap();
            let without = g.commit("without");
            let gone = follower.at(&without).unwrap();
            let fresh = reason(&without, Profile::OwlRl);
            assert_same(&gone, &fresh, &format!("{what} without {from} {p} {o}"));
            let mut g = without.branch();
            assert!(put(&mut g, &id(from), &id(p), &id(o)));
            let again = g.commit("again");
            let back = gone.at(&again).unwrap();
            let fresh = reason(&again, Profile::OwlRl);
            assert_same(&back, &fresh, &format!("{what} with {from} {p} {o} again"));
        }
    }
}

#[test]
fn types_of_literals_are_derived_only_where_a_rule_can_read_them() {
    let mut triples = vec![
        (":p".to_string(), "rdfs:range", "xsd:integer".to_string()),
        (":q".to_string(), "rdfs:range", "rdfs:Literal".to_string()),
    ];
    for i in 0..50 {
        triples.push((format!(":a{i}"), ":p", format!("\"{i}\"^^xsd:integer")));
        triples.push((format!(":a{i}"), ":r", format!("\"text {i}\"")));
    }
    let types = |triples: &[(String, &str, String)]| {
        let triples: Vec<_> = triples.iter().map(|(s, p, o)| (&**s, *p, &**o)).collect();
        let r = reason(&snapshot(&triples, &[]), Profile::OwlRl);
        let facts = r.datalog().relation("t").unwrap();
        let typed = |f: &&Vec<Term>| {
            f[0].as_str().unwrap().starts_with('"') && f[1].as_str() == Some(RDF_TYPE)
        };
        facts.iter().filter(typed).count()
    };
    // The range gives its type to the values of :p; nothing else needs one.
    assert_eq!(types(&triples), 50);
    triples.push((
        "xsd:string".to_string(),
        "rdfs:subClassOf",
        ":Text".to_string(),
    ));
    // xsd:string and :Text, for the texts.
    assert_eq!(types(&triples), 50 + 2 * 50);
}

#[test]
fn named_graphs_are_not_reasoned_over() {
    let mut g = Graph::new_multi(true);
    add(&mut g, ":A", "rdfs:subClassOf", ":B");
    let default_only = g.commit("");
    g.add_node(&id(":x")).unwrap();
    let key = format!("{} {}", id("rdf:type"), id(":g"));
    g.add_parallel_edge(
        &id(":x"),
        &id(":A"),
        Some(&key),
        1,
        std::iter::empty::<(&str, Value)>(),
    )
    .unwrap();
    let with_named = g.commit("");
    for profile in [Profile::Rdfs, Profile::OwlRl] {
        let r = reason(&with_named, profile);
        assert!(!holds(&r, (":x", "rdf:type", ":B")));
        assert!(!holds(&r, (":x", "rdf:type", ":A")));
        // The named graph contributes nothing at all.
        let alone = reason(&default_only, profile);
        assert_eq!(r.triples(), alone.triples(), "{profile:?}");
        assert_eq!(r.fact_count(), alone.fact_count(), "{profile:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// Class-level reasoning.

use crate::algorithms::rng::Rng;
use crate::datalog::compile::{compile_rules, compile_with_own};
use crate::datalog::{Datalog, DatalogOptions, Term};
use crate::sssp::{UpdateMode, UpdatePolicy};

enum ClassExpect {
    Sub(&'static str, &'static str),
    NotSub(&'static str, &'static str),
    Unsat(&'static str, &'static str),
    Sat(&'static str),
}

struct ClassCase {
    triples: &'static [(&'static str, &'static str, &'static str)],
    lists: &'static [(&'static str, &'static [&'static str])],
    expect: &'static [ClassExpect],
}

use ClassExpect::{NotSub, Sat, Sub, Unsat};

const CLASS_CASES: &[ClassCase] = &[
    // An intersection of superclasses: the instance rules alone do not derive C ⊑ I.
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", ":A"),
            (":C", "rdfs:subClassOf", ":B"),
            (":I", "owl:intersectionOf", "_:l"),
            (":D", "rdfs:subClassOf", ":C"),
        ],
        lists: &[("_:l", &[":A", ":B"])],
        expect: &[
            Sub(":C", ":I"),
            Sub(":D", ":I"),
            Sub(":D", ":A"),
            NotSub(":A", ":I"),
        ],
    },
    ClassCase {
        triples: &[
            (":U", "owl:unionOf", "_:l"),
            (":C", "rdfs:subClassOf", ":A"),
        ],
        lists: &[("_:l", &[":A", ":B"])],
        expect: &[Sub(":C", ":U"), NotSub(":U", ":C")],
    },
    // A value restriction gives the fresh instance a value: domains and existentials follow.
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", ":H"),
            (":H", "owl:hasValue", ":v"),
            (":H", "owl:onProperty", ":p"),
            (":p", "rdfs:subPropertyOf", ":q"),
            (":q", "rdfs:domain", ":D"),
            (":v", "rdf:type", ":E"),
            (":S", "owl:someValuesFrom", ":E"),
            (":S", "owl:onProperty", ":q"),
            (":T", "owl:someValuesFrom", "owl:Thing"),
            (":T", "owl:onProperty", ":p"),
            (":H2", "owl:hasValue", ":v"),
            (":H2", "owl:onProperty", ":q"),
        ],
        lists: &[],
        expect: &[
            Sub(":C", ":D"),
            Sub(":C", ":S"),
            Sub(":C", ":T"),
            Sub(":C", ":H2"),
            Sat(":C"),
        ],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", ":A"),
            (":C", "rdfs:subClassOf", ":B"),
            (":A", "owl:disjointWith", ":B"),
            (":D", "rdfs:subClassOf", ":C"),
            (":E", "rdfs:subClassOf", ":A"),
        ],
        lists: &[],
        expect: &[
            Unsat(":C", "class:cax-dw"),
            Unsat(":D", "class:cax-dw"),
            Sat(":E"),
            Sat(":A"),
        ],
    },
    ClassCase {
        triples: &[(":C", "rdfs:subClassOf", "owl:Nothing")],
        lists: &[],
        expect: &[Unsat(":C", "class:cls-nothing2")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", ":A"),
            (":C", "rdfs:subClassOf", ":B"),
            (":A", "owl:complementOf", ":B"),
        ],
        lists: &[],
        expect: &[Unsat(":C", "class:cls-com")],
    },
    ClassCase {
        triples: &[
            (":x", "rdf:type", "owl:AllDisjointClasses"),
            (":x", "owl:members", "_:m"),
            (":C", "rdfs:subClassOf", ":A"),
            (":C", "rdfs:subClassOf", ":B"),
        ],
        lists: &[("_:m", &[":A", ":Z", ":B"])],
        expect: &[Unsat(":C", "class:cax-adc")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", ":R"),
            (":R", "owl:maxCardinality", "0"),
            (":R", "owl:onProperty", ":p"),
            (":C", "rdfs:subClassOf", ":H"),
            (":H", "owl:hasValue", ":v"),
            (":H", "owl:onProperty", ":p"),
        ],
        lists: &[],
        expect: &[Unsat(":C", "class:cls-maxc1")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", ":R"),
            (":R", "owl:maxQualifiedCardinality", "0"),
            (":R", "owl:onProperty", ":p"),
            (":R", "owl:onClass", ":E"),
            (":C", "rdfs:subClassOf", ":H"),
            (":H", "owl:hasValue", ":v"),
            (":H", "owl:onProperty", ":p"),
            (":v", "rdf:type", ":E"),
        ],
        lists: &[],
        expect: &[Unsat(":C", "class:cls-maxqc1")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", ":R"),
            (":R", "owl:maxQualifiedCardinality", "0"),
            (":R", "owl:onProperty", ":p"),
            (":R", "owl:onClass", "owl:Thing"),
            (":C", "rdfs:subClassOf", ":H"),
            (":H", "owl:hasValue", ":v"),
            (":H", "owl:onProperty", ":p"),
        ],
        lists: &[],
        expect: &[Unsat(":C", "class:cls-maxqc2")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", ":H1"),
            (":H1", "owl:hasValue", ":v"),
            (":H1", "owl:onProperty", ":p"),
            (":C", "rdfs:subClassOf", ":H2"),
            (":H2", "owl:hasValue", ":v"),
            (":H2", "owl:onProperty", ":q"),
            (":p", "owl:propertyDisjointWith", ":q"),
        ],
        lists: &[],
        expect: &[Unsat(":C", "class:prp-pdw")],
    },
    // C is a subclass of `p some D`. Along subproperties: domains, ranges, wider restrictions.
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "rdfs:subPropertyOf", ":q"),
            (":q", "rdfs:domain", ":A"),
            (":C", "owl:disjointWith", ":A"),
            (":D", "rdfs:subClassOf", ":E"),
            ("_:s", "owl:someValuesFrom", ":E"),
            ("_:s", "owl:onProperty", ":q"),
            ("_:o", "owl:someValuesFrom", ":F"),
            ("_:o", "owl:onProperty", ":q"),
            ("_:n", "owl:someValuesFrom", ":D"),
            ("_:n", "owl:onProperty", ":n"),
        ],
        lists: &[],
        expect: &[
            Sub(":C", ":A"),
            Sub(":C", "_:s"),
            NotSub(":C", "_:o"),
            NotSub(":C", "_:n"),
            NotSub(":D", ":A"),
            Sat(":D"),
            Unsat(":C", "class:properties"),
            Unsat(":C", "class:some-prp-dom"),
            Unsat(":C", "class:some"),
        ],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "rdfs:subPropertyOf", ":q"),
            (":q", "rdfs:range", ":F"),
            (":D", "owl:disjointWith", ":F"),
        ],
        lists: &[],
        expect: &[
            Unsat(":C", "class:value"),
            Unsat(":C", "class:value-prp-rng"),
            Unsat(":C", "class:value-cax-dw"),
            Unsat(":C", "class:some-unsat"),
            Sat(":D"),
        ],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":q", "rdfs:subPropertyOf", ":p"),
            (":q", "rdfs:range", ":F"),
            (":D", "owl:disjointWith", ":F"),
            (":q", "rdfs:domain", ":A"),
            (":C", "owl:disjointWith", ":A"),
        ],
        lists: &[],
        expect: &[Sat(":C")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "owl:equivalentProperty", ":q"),
            (":q", "rdfs:range", ":F"),
            (":D", "owl:disjointWith", ":F"),
        ],
        lists: &[],
        expect: &[Unsat(":C", "class:value-prp-rng")],
    },
    // Along inverses, in both directions of the axiom, and symmetric properties.
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "owl:inverseOf", ":q"),
            (":q", "rdfs:range", ":A"),
            (":C", "owl:disjointWith", ":A"),
        ],
        lists: &[],
        expect: &[
            Sub(":C", ":A"),
            Unsat(":C", "class:prp-inv1"),
            Unsat(":C", "class:some-prp-rng"),
        ],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":q", "owl:inverseOf", ":p"),
            (":q", "rdfs:domain", ":F"),
            (":D", "owl:disjointWith", ":F"),
        ],
        lists: &[],
        expect: &[
            NotSub(":C", ":F"),
            Unsat(":C", "class:prp-inv2"),
            Unsat(":C", "class:value-prp-dom"),
        ],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "rdf:type", "owl:SymmetricProperty"),
            (":p", "rdfs:domain", ":F"),
            (":D", "owl:disjointWith", ":F"),
        ],
        lists: &[],
        expect: &[
            Sub(":C", ":F"),
            Unsat(":C", "class:prp-symp"),
            Unsat(":C", "class:value-prp-dom"),
        ],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "owl:inverseOf", ":m"),
            (":q", "owl:inverseOf", ":m"),
            ("_:s", "rdfs:subClassOf", ":A"),
            (":C", "owl:disjointWith", ":A"),
            ("_:s", "owl:someValuesFrom", "owl:Thing"),
            ("_:s", "owl:onProperty", ":q"),
        ],
        lists: &[],
        expect: &[Sub(":C", "_:s"), Unsat(":C", "class:some-cls-svf2")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "owl:inverseOf", ":q"),
            ("_:s", "rdfs:subClassOf", ":F"),
            (":D", "owl:disjointWith", ":F"),
            ("_:s", "owl:someValuesFrom", "owl:Thing"),
            ("_:s", "owl:onProperty", ":q"),
        ],
        lists: &[],
        expect: &[Unsat(":C", "class:value-cls-svf2")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:h"),
            ("_:h", "owl:hasValue", ":v"),
            ("_:h", "owl:onProperty", ":p"),
            (":p", "owl:inverseOf", ":q"),
            (":q", "rdfs:range", ":A"),
            (":C", "owl:disjointWith", ":A"),
        ],
        lists: &[],
        expect: &[Sub(":C", ":A"), Unsat(":C", "class:prp-rng")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:h"),
            ("_:h", "owl:hasValue", ":v"),
            ("_:h", "owl:onProperty", ":p"),
            (":p", "owl:inverseOf", ":m"),
            (":q", "owl:inverseOf", ":m"),
            (":q", "rdfs:domain", ":A"),
            (":C", "owl:disjointWith", ":A"),
        ],
        lists: &[],
        expect: &[Sub(":C", ":A"), Unsat(":C", "class:prp-inv")],
    },
    // Wider in the property and in the class at once, without a restriction between them.
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "rdfs:subPropertyOf", ":q"),
            (":D", "rdfs:subClassOf", ":E"),
            ("_:s", "rdfs:subClassOf", ":A"),
            (":C", "owl:disjointWith", ":A"),
            ("_:s", "owl:someValuesFrom", ":E"),
            ("_:s", "owl:onProperty", ":q"),
        ],
        lists: &[],
        expect: &[
            Sub(":C", ":A"),
            Unsat(":C", "class:some-cls-svf1"),
            Unsat(":C", "class:scm-spo"),
        ],
    },
    // What the required value cannot be.
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "rdfs:range", ":F"),
            (":F", "rdfs:subClassOf", "owl:Nothing"),
        ],
        lists: &[],
        expect: &[Unsat(":C", "class:value-cls-nothing2")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "rdfs:range", ":F"),
            (":D", "rdfs:subClassOf", ":G"),
            (":F", "owl:disjointWith", ":G"),
        ],
        lists: &[],
        expect: &[Unsat(":C", "class:value-cax-sco"), Sat(":D")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "rdfs:range", ":F"),
            (":F", "owl:complementOf", ":D"),
        ],
        lists: &[],
        expect: &[Unsat(":C", "class:value-cls-com")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":p", "rdfs:range", ":F"),
            ("_:x", "rdf:type", "owl:AllDisjointClasses"),
            ("_:x", "owl:members", "_:m"),
        ],
        lists: &[("_:m", &[":F", ":Z", ":D"])],
        expect: &[Unsat(":C", "class:value-cax-adc")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":D", "rdfs:subClassOf", "_:s"),
            (":q", "rdfs:domain", ":F"),
            (":p", "rdfs:range", ":G"),
            (":F", "owl:disjointWith", ":G"),
            ("_:s", "owl:someValuesFrom", ":E"),
            ("_:s", "owl:onProperty", ":q"),
        ],
        lists: &[],
        expect: &[Sat(":D"), Unsat(":C", "class:value-some")],
    },
    ClassCase {
        triples: &[
            (":C", "rdfs:subClassOf", "_:r"),
            ("_:r", "owl:someValuesFrom", ":D"),
            ("_:r", "owl:onProperty", ":p"),
            (":D", "rdfs:subClassOf", "_:s"),
            (":q", "rdfs:range", ":F"),
            (":F", "owl:disjointWith", ":E"),
            ("_:s", "owl:someValuesFrom", ":E"),
            ("_:s", "owl:onProperty", ":q"),
        ],
        lists: &[],
        expect: &[
            Unsat(":D", "class:some-unsat"),
            Unsat(":C", "class:value-unsat"),
        ],
    },
];

#[test]
fn class_level_rules_decide_subsumption_and_satisfiability() {
    let mut explained = BTreeSet::new();
    for (k, case) in CLASS_CASES.iter().enumerate() {
        let r = reason(&snapshot(case.triples, case.lists), Profile::OwlRl);
        for e in case.expect {
            match e {
                Sub(a, b) => assert!(r.is_subclass(&id(a), &id(b)), "case {k}: {a} ⊑ {b}"),
                NotSub(a, b) => assert!(!r.is_subclass(&id(a), &id(b)), "case {k}: not {a} ⊑ {b}"),
                Sat(c) => assert!(!r.is_unsatisfiable(&id(c)), "case {k}: {c} satisfiable"),
                Unsat(c, rule) => {
                    assert!(r.is_unsatisfiable(&id(c)), "case {k}: {c} unsatisfiable");
                    assert!(r.unsatisfiable_classes().contains(&id(c)));
                    let steps = r.explain_unsatisfiable(&id(c)).unwrap().unwrap();
                    assert_eq!(steps[0].relation, "unsat");
                    let used: Vec<_> = steps.iter().filter_map(|s| s.rule.as_deref()).collect();
                    assert!(used.contains(rule), "case {k}: {c}: {used:?}");
                    assert!(
                        steps.iter().all(|s| RELATIONS.contains(&&*s.relation)),
                        "{steps:?}"
                    );
                    check_explanation(&r, &steps);
                    explained.extend(used.into_iter().map(str::to_owned));
                }
            }
        }
    }
    // Every rule about the values of restrictions is in one of the explanations.
    let missing: Vec<_> = rules::OWL_VALUE_RULES
        .iter()
        .map(|rule| rule.name)
        .filter(|&name| !explained.contains(name))
        .collect();
    assert!(missing.is_empty(), "{missing:?}");
    // The intersection is not a subclass of the conjuncts' subclass at the instance level.
    let r = reason(
        &snapshot(CLASS_CASES[0].triples, CLASS_CASES[0].lists),
        Profile::OwlRl,
    );
    assert!(!r.contains(&id(":C"), &id("rdfs:subClassOf"), &id(":I")));
    assert!(r.unsatisfiable_classes().is_empty());
}

/// An ontology of up to four classes, three properties and restrictions, with its models: a class
/// expression is a number, `THING`, `NOTHING` or from `EXPRESSIONS` on one of `expressions`.
struct Small {
    /// `(property, class)` of `someValuesFrom`; no class for `hasValue :v`.
    expressions: Vec<(usize, Option<usize>)>,
    axioms: Vec<Axiom>,
}

const THING: usize = 4;
const NOTHING: usize = 5;
const EXPRESSIONS: usize = 6;

#[derive(Clone, Copy, Debug)]
enum Axiom {
    SubClass(usize, usize),
    SameClass(usize, usize),
    Disjoint(usize, usize),
    AllDisjoint([usize; 3]),
    Complement(usize, usize),
    Both(usize, usize, usize),
    Either(usize, usize, usize),
    SubProperty(usize, usize),
    SameProperty(usize, usize),
    Inverse(usize, usize),
    Symmetric(usize),
    Domain(usize, usize),
    Range(usize, usize),
}

/// An interpretation over up to four individuals, of which `:v` is the first: the members of each
/// class and the values of each individual for each property, as bits.
struct Model {
    size: usize,
    classes: [u8; 4],
    values: [[u8; 4]; 3],
}

impl Model {
    fn inverse(&self, p: usize) -> [u8; 4] {
        let has = |y: usize, x: usize| ((self.values[p][y] >> x) & 1) << y;
        std::array::from_fn(|x| (0..self.size).map(|y| has(y, x)).sum())
    }

    fn within(p: [u8; 4], q: [u8; 4]) -> bool {
        p.iter().zip(q).all(|(x, y)| x & !y == 0)
    }

    /// The members of every class expression.
    fn members(&self, small: &Small) -> Vec<u8> {
        let mut members = self.classes.to_vec();
        members.extend([(1 << self.size) - 1, 0]);
        for &(p, class) in &small.expressions {
            let wanted = class.map_or(1, |c| members[c]);
            let has = |x: usize| u8::from(self.values[p][x] & wanted != 0) << x;
            members.push((0..self.size).map(has).sum());
        }
        members
    }

    fn satisfies(&self, axiom: Axiom, of: &[u8]) -> bool {
        let values = |p: usize| (0..self.size).map(move |x| (1u8 << x, self.values[p][x]));
        match axiom {
            Axiom::SubClass(a, b) => of[a] & !of[b] == 0,
            Axiom::SameClass(a, b) => of[a] == of[b],
            Axiom::Disjoint(a, b) => of[a] & of[b] == 0,
            Axiom::AllDisjoint([a, b, c]) => {
                of[a] & of[b] == 0 && of[a] & of[c] == 0 && of[b] & of[c] == 0
            }
            Axiom::Complement(a, b) => of[a] == of[THING] & !of[b],
            Axiom::Both(a, b, c) => of[a] == of[b] & of[c],
            Axiom::Either(a, b, c) => of[a] == of[b] | of[c],
            Axiom::SubProperty(p, q) => Model::within(self.values[p], self.values[q]),
            Axiom::SameProperty(p, q) => self.values[p] == self.values[q],
            Axiom::Inverse(p, q) => self.values[p] == self.inverse(q),
            Axiom::Symmetric(p) => self.values[p] == self.inverse(p),
            Axiom::Domain(p, c) => values(p).all(|(x, y)| y == 0 || x & of[c] != 0),
            Axiom::Range(p, c) => values(p).all(|(_, y)| y & !of[c] == 0),
        }
    }
}

impl Small {
    fn random(rng: &mut Rng) -> Small {
        let mut expressions = Vec::new();
        for k in 0..2 + rng.below(3) {
            let class = match rng.below(6) {
                0 => None,
                1 => Some(THING),
                2 | 3 => Some(rng.below(EXPRESSIONS as u64 + k) as usize),
                _ => Some(rng.below(4) as usize),
            };
            expressions.push((rng.below(3) as usize, class));
        }
        Small {
            expressions,
            axioms: Vec::new(),
        }
    }

    fn axiom(&self, rng: &mut Rng) -> Axiom {
        let any = EXPRESSIONS + self.expressions.len();
        let p = [0; 2].map(|_| rng.below(3) as usize);
        let c = [0; 2].map(|_| rng.below(4) as usize);
        let e = rng.below(any as u64) as usize;
        let r = EXPRESSIONS + rng.below(self.expressions.len() as u64) as usize;
        match rng.below(20) {
            0..=3 => Axiom::SubClass(c[0], r),
            4 | 5 => Axiom::SubClass(c[0], c[1]),
            6 => Axiom::SubClass(r, e),
            7 => Axiom::SameClass(c[0], e),
            8 | 9 => Axiom::Disjoint(c[0], e),
            10 => Axiom::AllDisjoint([c[0], (c[0] + 1) % 4, (c[0] + 2) % 4]),
            11 => Axiom::Complement(c[0], e),
            12 => Axiom::Both(c[0], c[1], e),
            13 => Axiom::Either(c[0], c[1], e),
            14 => Axiom::SubProperty(p[0], p[1]),
            15 => match rng.below(2) {
                0 => Axiom::SameProperty(p[0], p[1]),
                _ => Axiom::Symmetric(p[0]),
            },
            16 | 17 => Axiom::Inverse(p[0], p[1]),
            18 => Axiom::Domain(p[0], e),
            _ => Axiom::Range(p[0], e),
        }
    }

    fn name(class: usize) -> String {
        match class {
            THING => id("owl:Thing"),
            NOTHING => id("owl:Nothing"),
            _ if class < THING => id(&format!(":A{class}")),
            _ => format!("_:r{class}"),
        }
    }

    fn snapshot(&self) -> Snapshot {
        let mut g = Graph::new_multi(true);
        let class = Small::name;
        let property = |p: usize| format!(":p{p}");
        let mut link = |s: &str, p: &str, o: &str| {
            put(&mut g, &id(s), &id(p), &id(o));
        };
        for (k, &(p, filler)) in self.expressions.iter().enumerate() {
            let r = class(EXPRESSIONS + k);
            link(&r, "owl:onProperty", &property(p));
            match filler {
                Some(c) => link(&r, "owl:someValuesFrom", &class(c)),
                None => link(&r, "owl:hasValue", ":v"),
            }
        }
        for (k, &axiom) in self.axioms.iter().enumerate() {
            let mut list = |s: &str, p: &str, items: &[usize]| {
                let cell = |i: usize| format!("_:l{k}_{i}");
                link(s, p, &cell(0));
                for (i, &item) in items.iter().enumerate() {
                    link(&cell(i), "rdf:first", &class(item));
                    let last = i + 1 == items.len();
                    let rest = if last { "rdf:nil".into() } else { cell(i + 1) };
                    link(&cell(i), "rdf:rest", &rest);
                }
            };
            let (s, p, o) = match axiom {
                Axiom::Both(a, b, c) => {
                    list(&class(a), "owl:intersectionOf", &[b, c]);
                    continue;
                }
                Axiom::Either(a, b, c) => {
                    list(&class(a), "owl:unionOf", &[b, c]);
                    continue;
                }
                Axiom::AllDisjoint(all) => {
                    list(&format!("_:x{k}"), "owl:members", &all);
                    let kind = "owl:AllDisjointClasses".to_string();
                    (format!("_:x{k}"), "rdf:type", kind)
                }
                Axiom::SubClass(a, b) => (class(a), "rdfs:subClassOf", class(b)),
                Axiom::SameClass(a, b) => (class(a), "owl:equivalentClass", class(b)),
                Axiom::Disjoint(a, b) => (class(a), "owl:disjointWith", class(b)),
                Axiom::Complement(a, b) => (class(a), "owl:complementOf", class(b)),
                Axiom::SubProperty(p, q) => (property(p), "rdfs:subPropertyOf", property(q)),
                Axiom::SameProperty(p, q) => (property(p), "owl:equivalentProperty", property(q)),
                Axiom::Inverse(p, q) => (property(p), "owl:inverseOf", property(q)),
                Axiom::Symmetric(p) => (property(p), "rdf:type", "owl:SymmetricProperty".into()),
                Axiom::Domain(p, c) => (property(p), "rdfs:domain", class(c)),
                Axiom::Range(p, c) => (property(p), "rdfs:range", class(c)),
            };
            link(&s, p, &o);
        }
        g.commit("small")
    }
}

/// What the reasoner derives about the classes, in the numbers of the ontology.
struct Conclusions {
    classes: Vec<(usize, usize)>,
    properties: Vec<(usize, usize)>,
    inverses: Vec<(usize, usize)>,
    /// The values in the class `.1` for the property `.0` are in the class `.2`.
    values: Vec<(usize, usize, usize)>,
}

fn facts(r: &Reasoner, relation: &str) -> BTreeSet<Vec<String>> {
    let all = r.datalog().relation(relation).unwrap();
    all.iter().map(|fact| strings(fact)).collect()
}

impl Conclusions {
    fn of(r: &Reasoner, small: &Small) -> Conclusions {
        let names: BTreeMap<String, usize> = (0..EXPRESSIONS + small.expressions.len())
            .map(|c| (Small::name(c), c))
            .collect();
        let property = |p: &String| p[p.len() - 1..].parse::<usize>().unwrap();
        let pairs = |relation| -> Vec<(usize, usize)> {
            let facts = facts(r, relation).into_iter();
            facts.map(|f| (property(&f[0]), property(&f[1]))).collect()
        };
        let mut out = Conclusions {
            classes: Vec::new(),
            properties: pairs("psub"),
            inverses: pairs("pinv"),
            values: Vec::new(),
        };
        for relation in ["ptype", "rtype", "unsat", "rnone"] {
            for f in facts(r, relation) {
                let above = f.get(1).map_or(NOTHING, |d| names[d]);
                out.classes.push((names[&f[0]], above));
            }
        }
        for relation in ["vtype", "vnone"] {
            for f in facts(r, relation) {
                let class = f.get(2).map_or(NOTHING, |e| names[e]);
                out.values.push((property(&f[0]), names[&f[1]], class));
            }
        }
        out
    }

    fn check(&self, small: &Small, m: &Model, of: &[u8]) {
        let model = || {
            let Model {
                classes, values, ..
            } = m;
            let Small {
                expressions,
                axioms,
            } = small;
            format!("{expressions:?} {axioms:?}: {classes:?} {values:?}")
        };
        for &(a, b) in &self.classes {
            assert!(of[a] & !of[b] == 0, "{a} ⊑ {b} in {}", model());
        }
        for &(p, q) in &self.properties {
            let holds = Model::within(m.values[p], m.values[q]);
            assert!(holds, "{p} ⊑ {q} in {}", model());
        }
        for &(p, q) in &self.inverses {
            let holds = Model::within(m.values[p], m.inverse(q));
            assert!(holds, "{p} ⊑ {q}⁻ in {}", model());
        }
        for &(p, d, e) in &self.values {
            let holds = m.values[p].iter().all(|y| y & of[d] & !of[e] == 0);
            assert!(holds, "values of {p} in {d} are in {e} in {}", model());
        }
    }
}

#[test]
fn conclusions_about_classes_hold_in_every_small_model() {
    // All models of one and of two individuals.
    let (mut models, mut unsatisfiable, mut by_values) = (0u64, 0u32, 0u32);
    let mut rng = Rng::new(853);
    for _ in 0..240 / ONE_IN {
        let mut small = Small::random(&mut rng);
        small.axioms = (0..4 + rng.below(8))
            .map(|_| small.axiom(&mut rng))
            .collect();
        let r = reason(&small.snapshot(), Profile::OwlRl);
        let conclusions = Conclusions::of(&r, &small);
        for class in r.unsatisfiable_classes() {
            unsatisfiable += 1;
            let steps = r.explain_unsatisfiable(&class).unwrap().unwrap();
            check_explanation(&r, &steps);
            let new = |rule: &str| rules::OWL_VALUE_RULES.iter().any(|r| r.name == rule);
            by_values += u32::from(steps.iter().filter_map(|s| s.rule.as_deref()).any(new));
        }
        let (on_properties, on_classes): (Vec<Axiom>, Vec<Axiom>) =
            small.axioms.iter().partition(|a| {
                matches!(
                    a,
                    Axiom::SubProperty(..)
                        | Axiom::SameProperty(..)
                        | Axiom::Inverse(..)
                        | Axiom::Symmetric(..)
                )
            });
        for size in 1..=2usize {
            let (row, pairs) = ((1u32 << size) - 1, size * size);
            for bits in 0..1u32 << (3 * pairs) {
                let mut m = Model {
                    size,
                    classes: [0; 4],
                    values: [[0; 4]; 3],
                };
                for (p, values) in m.values.iter_mut().enumerate() {
                    for (x, of_x) in values.iter_mut().take(size).enumerate() {
                        *of_x = ((bits >> (p * pairs + x * size)) & row) as u8;
                    }
                }
                if !on_properties.iter().all(|&a| m.satisfies(a, &[])) {
                    continue;
                }
                for bits in 0..1u32 << (4 * size) {
                    m.classes = std::array::from_fn(|c| ((bits >> (c * size)) & row) as u8);
                    let of = m.members(&small);
                    if on_classes.iter().all(|&a| m.satisfies(a, &of)) {
                        models += 1;
                        conclusions.check(&small, &m, &of);
                    }
                }
            }
        }
    }
    assert!(
        models > 10_000 && unsatisfiable > 20 && by_values > 10,
        "{models} models, {unsatisfiable} unsatisfiable classes, {by_values} by values"
    );
    // Models of up to four individuals, with axioms that hold in them.
    let mut subsumptions = 0;
    for _ in 0..3_000 / ONE_IN {
        let mut small = Small::random(&mut rng);
        let size = 1 + rng.below(4) as usize;
        let mut bits = |quarters: u64| -> u8 {
            let mut one = |x: usize| u8::from(rng.below(4) < quarters) << x;
            (0..size).map(&mut one).sum()
        };
        let mut m = Model {
            size,
            classes: [0; 4].map(|_: u8| bits(2)),
            values: [[0; 4]; 3],
        };
        for values in &mut m.values {
            values[..size].fill_with(|| bits(1));
        }
        // Independent properties are seldom inverses or subproperties.
        for p in 0..3 {
            let inverse = m.inverse((p + 2) % 3);
            let (own, other) = (m.inverse(p), m.values[(p + 2) % 3]);
            let kind = rng.below(5);
            for x in 0..size {
                match kind {
                    0 => m.values[p][x] = inverse[x],
                    1 => m.values[p][x] |= other[x],
                    2 => m.values[p][x] |= own[x],
                    _ => {}
                }
            }
        }
        let of = m.members(&small);
        let drawn: Vec<Axiom> = (0..60).map(|_| small.axiom(&mut rng)).collect();
        small.axioms = drawn;
        small.axioms.retain(|&a| m.satisfies(a, &of));
        let conclusions = Conclusions::of(&reason(&small.snapshot(), Profile::OwlRl), &small);
        subsumptions += conclusions.classes.len();
        conclusions.check(&small, &m, &of);
    }
    assert!(subsumptions > 5_000, "{subsumptions}");
}

/// The class-level relations of a small ontology from the closed triples: every rule is applied to
/// everything until nothing is new.
fn naive_class_level(r: &Reasoner) -> BTreeMap<&'static str, BTreeSet<Vec<String>>> {
    type Pairs = Vec<(String, String)>;
    let triples = facts(r, "t");
    let of = |p: &str| -> Pairs {
        let p = id(p);
        let of_p = triples.iter().filter(|t| t[1] == p);
        of_p.map(|t| (t[0].clone(), t[2].clone())).collect()
    };
    let typed = |class: &str| -> Vec<String> {
        let class = id(class);
        let all = of("rdf:type").into_iter().filter(|(_, c)| *c == class);
        all.map(|(x, _)| x).collect()
    };
    let (first, rest) = (of("rdf:first"), of("rdf:rest"));
    let lists = |p: &str| -> Vec<(String, Vec<String>)> {
        let next = |of: &Pairs, c: &String| of.iter().find(|(x, _)| x == c).unwrap().1.clone();
        let list = |mut cell: String| {
            let mut items = Vec::new();
            while cell != id("rdf:nil") {
                items.push(next(&first, &cell));
                cell = next(&rest, &cell);
            }
            items
        };
        of(p).into_iter().map(|(x, l)| (x, list(l))).collect()
    };
    let (both, either) = (lists("owl:intersectionOf"), lists("owl:unionOf"));
    let (thing, nothing) = (id("owl:Thing"), id("owl:Nothing"));
    let mut disjoint = of("owl:disjointWith");
    disjoint.extend(of("owl:complementOf"));
    let all_disjoint = typed("owl:AllDisjointClasses");
    for (x, items) in lists("owl:members") {
        if all_disjoint.contains(&x) {
            for (i, a) in items.iter().enumerate() {
                disjoint.extend(items[i + 1..].iter().map(|b| (a.clone(), b.clone())));
            }
        }
    }
    let above = of("rdfs:subClassOf");
    let mut classes = above.clone();
    for (a, b) in of("owl:equivalentClass") {
        classes.extend([(a.clone(), b.clone()), (b, a)]);
    }
    let wider = of("rdfs:subPropertyOf");
    let mut inverse = of("owl:inverseOf");
    inverse.extend(of("owl:inverseOf").into_iter().map(|(p, q)| (q, p)));
    let symmetric = typed("owl:SymmetricProperty").into_iter();
    inverse.extend(symmetric.map(|p| (p.clone(), p)));
    let (domains, ranges) = (of("rdfs:domain"), of("rdfs:range"));
    let on: BTreeMap<String, String> = of("owl:onProperty").into_iter().collect();
    let with = |p: &str| -> Vec<(String, String, String)> {
        let all = of(p).into_iter();
        all.map(|(r, d)| (r.clone(), on[&r].clone(), d)).collect()
    };
    let (some, value) = (with("owl:someValuesFrom"), with("owl:hasValue"));
    let mut known: BTreeMap<&'static str, BTreeSet<Vec<String>>> = [
        "psub", "pinv", "some", "vtype", "rtype", "ptype", "pval", "vnone", "rnone", "unsat",
    ]
    .map(|name| (name, BTreeSet::new()))
    .into();
    known.insert("class", facts(r, "class"));
    loop {
        let mut new: Vec<(&'static str, Vec<String>)> = Vec::new();
        let mut add = |relation: &'static str, fact: &[&String]| {
            new.push((relation, fact.iter().map(|x| (*x).clone()).collect()));
        };
        let has = |relation: &str, fact: &[&String]| {
            let fact: Vec<String> = fact.iter().map(|x| (*x).clone()).collect();
            known[relation].contains(&fact)
        };
        for (_, p, _) in some.iter().chain(&value) {
            add("psub", &[p, p]);
        }
        for (one, other) in [("psub", "pinv"), ("pinv", "psub")] {
            for pq in &known[one] {
                for (_, r) in wider.iter().filter(|(q, _)| *q == pq[1]) {
                    add(one, &[&pq[0], r]);
                }
                for (_, r) in inverse.iter().filter(|(q, _)| *q == pq[1]) {
                    add(other, &[&pq[0], r]);
                }
            }
        }
        for (r, p, d) in &some {
            add("some", &[r, p, d]);
            add("vtype", &[p, d, d]);
            for (relation, of_member, of_value) in
                [("psub", &domains, &ranges), ("pinv", &ranges, &domains)]
            {
                for (_, e) in of_member.iter().filter(|(q, _)| has(relation, &[p, q])) {
                    add("rtype", &[r, e]);
                }
                for (_, e) in of_value.iter().filter(|(q, _)| has(relation, &[p, q])) {
                    add("vtype", &[p, d, e]);
                }
            }
            for (s, q, e) in &some {
                if has("psub", &[p, q]) && (*e == thing || has("vtype", &[p, d, e])) {
                    add("rtype", &[r, s]);
                }
                if has("pinv", &[p, q]) && *e == thing {
                    add("vtype", &[p, d, s]);
                }
            }
            if has("vnone", &[p, d]) {
                add("rnone", &[r]);
            }
        }
        for v in &known["vtype"] {
            let (p, d, e) = (&v[0], &v[1], &v[2]);
            for (_, f) in above.iter().filter(|(x, _)| x == e) {
                add("vtype", &[p, d, f]);
            }
            for r in known["rtype"].iter().filter(|r| r[0] == *e) {
                add("vtype", &[p, d, &r[1]]);
            }
            let clash = |(a, b): &(String, String)| a == e && has("vtype", &[p, d, b]);
            let empty = *e == nothing || has("unsat", &[e]) || has("rnone", &[e]);
            if empty || disjoint.iter().any(clash) {
                add("vnone", &[p, d]);
            }
        }
        for c in &known["class"] {
            add("ptype", &[&c[0], &c[0]]);
        }
        for m in &known["ptype"] {
            let (c, d) = (&m[0], &m[1]);
            for (_, e) in classes.iter().filter(|(x, _)| x == d) {
                add("ptype", &[c, e]);
            }
            for r in known["rtype"].iter().filter(|r| r[0] == *d) {
                add("ptype", &[c, &r[1]]);
            }
            for (i, items) in &both {
                if i == d {
                    items.iter().for_each(|x| add("ptype", &[c, x]));
                }
                if items.iter().all(|x| has("ptype", &[c, x])) {
                    add("ptype", &[c, i]);
                }
            }
            for (u, _) in either.iter().filter(|(_, items)| items.contains(d)) {
                add("ptype", &[c, u]);
            }
            for (_, p, y) in value.iter().filter(|(r, ..)| r == d) {
                add("pval", &[c, p, y]);
            }
            let clash = |(a, b): &(String, String)| a == d && has("ptype", &[c, b]);
            if *d == nothing || has("rnone", &[d]) || disjoint.iter().any(clash) {
                add("unsat", &[c]);
            }
        }
        for v in &known["pval"] {
            let (c, p, y) = (&v[0], &v[1], &v[2]);
            for pq in known["psub"].iter().filter(|pq| pq[0] == *p) {
                add("pval", &[c, &pq[1], y]);
            }
            for (_, e) in domains.iter().filter(|(q, _)| q == p) {
                add("ptype", &[c, e]);
            }
            for (_, e) in ranges.iter().filter(|(q, _)| has("pinv", &[p, q])) {
                add("ptype", &[c, e]);
            }
            for (r, ..) in value.iter().filter(|(_, q, z)| q == p && z == y) {
                add("ptype", &[c, r]);
            }
            for (r, ..) in some.iter().filter(|(_, q, d)| q == p && *d == thing) {
                add("ptype", &[c, r]);
            }
        }
        let size = |known: &BTreeMap<_, BTreeSet<_>>| known.values().map(BTreeSet::len).sum();
        let before: usize = size(&known);
        for (relation, fact) in new {
            known.get_mut(relation).unwrap().insert(fact);
        }
        if size(&known) == before {
            return known;
        }
    }
}

#[test]
fn class_level_rules_equal_a_naive_fixpoint() {
    let mut sizes: BTreeMap<&str, usize> = BTreeMap::new();
    let mut rng = Rng::new(8530);
    for k in 0..400 / ONE_IN {
        let mut small = Small::random(&mut rng);
        small.axioms = (0..4 + rng.below(12))
            .map(|_| small.axiom(&mut rng))
            .collect();
        let r = reason(&small.snapshot(), Profile::OwlRl);
        for (relation, naive) in naive_class_level(&r) {
            *sizes.entry(relation).or_default() += naive.len();
            let (expressions, axioms) = (&small.expressions, &small.axioms);
            assert_eq!(
                facts(&r, relation),
                naive,
                "{k}: {relation} of {expressions:?} {axioms:?}"
            );
        }
    }
    assert!(sizes.values().all(|&n| n > 10), "{sizes:?}");
}

#[test]
fn unsatisfiable_classes_are_those_with_a_derivation() {
    let bottom = id("owl:Nothing");
    let s = snapshot(
        &[
            (":X", "owl:equivalentClass", "owl:Nothing"),
            (":Y", "rdfs:subClassOf", ":X"),
            (":Z", "rdfs:subClassOf", ":W"),
        ],
        &[],
    );
    for profile in [Profile::OwlRl, Profile::Rdfs] {
        let r = reason(&s, profile);
        let owl = profile == Profile::OwlRl;
        for (class, empty) in [
            (bottom.clone(), owl),
            (id(":X"), owl),
            (id(":Y"), owl),
            (id(":Z"), false),
            (id(":unknown"), false),
        ] {
            assert_eq!(r.is_unsatisfiable(&class), empty, "{class}");
            let proof = r.explain_unsatisfiable(&class).unwrap();
            assert_eq!(proof.is_some(), empty, "{class}");
        }
        // The list leaves out owl:Nothing, which is empty by definition.
        let listed: &[String] = if owl { &[id(":X"), id(":Y")] } else { &[] };
        assert_eq!(r.unsatisfiable_classes(), listed);
    }
}

#[test]
fn equivalent_classes_group_mutual_subclasses() {
    let s = snapshot(
        &[
            (":A", "owl:equivalentClass", ":B"),
            (":B", "rdfs:subClassOf", ":C"),
            (":C", "rdfs:subClassOf", ":B"),
            (":D", "rdfs:subClassOf", ":A"),
            (":E", "rdfs:subClassOf", ":F"),
            (":F", "rdfs:subClassOf", ":E"),
        ],
        &[],
    );
    let r = reason(&s, Profile::OwlRl);
    assert_eq!(
        r.equivalent_classes(),
        vec![vec![id(":A"), id(":B"), id(":C")], vec![id(":E"), id(":F")]]
    );
    assert!(r.superclasses(&id(":D")).contains(&id(":C")));
    let rdfs = reason(&s, Profile::Rdfs);
    // RDFS ignores owl:equivalentClass.
    assert_eq!(
        rdfs.equivalent_classes(),
        vec![vec![id(":B"), id(":C")], vec![id(":E"), id(":F")]]
    );
    assert!(rdfs.unsatisfiable_classes().is_empty() && rdfs.inconsistencies().is_empty());
}

// ---------------------------------------------------------------------------------------------
// Explanations and materialization.

fn check_explanation(r: &Reasoner, steps: &[ExplanationStep]) {
    let view = crate::rdf::RdfView::new(r.snapshot()).unwrap();
    // The premises form an acyclic graph whose every step is reachable from the first.
    let mut state = vec![0u8; steps.len()];
    fn visit(i: usize, steps: &[ExplanationStep], state: &mut [u8]) {
        assert_ne!(state[i], 1, "a cycle through step {i}");
        if state[i] == 2 {
            return;
        }
        state[i] = 1;
        for &p in &steps[i].premises {
            assert!(p > i && p < steps.len(), "premise {p} of step {i}");
            visit(p, steps, state);
        }
        state[i] = 2;
    }
    visit(0, steps, &mut state);
    assert!(state.iter().all(|&s| s == 2), "unreachable steps");
    for s in steps {
        match s.kind {
            ExplanationKind::Asserted => {
                assert_eq!(s.relation, "triple");
                assert!(s.premises.is_empty() && s.rule.is_none());
                assert!(
                    view.contains(&s.fact[0], &s.fact[1], &s.fact[2], None),
                    "{s:?}"
                );
            }
            ExplanationKind::Axiom => assert!(s.premises.is_empty() && s.rule.is_some()),
            ExplanationKind::Inferred => {
                assert!(s.rule.is_some());
                if s.relation == "triple" {
                    assert!(
                        r.contains(&s.fact[0], &s.fact[1], &s.fact[2])
                            || s.fact[0].starts_with('"')
                    );
                }
            }
        }
    }
}

#[test]
fn explanations_are_well_formed_derivations() {
    for seed in 0..6 {
        let s = random_ontology(seed, 40);
        for profile in [Profile::Rdfs, Profile::OwlRl] {
            let r = reason(&s, profile);
            let inferred = r.inferred();
            for (s1, p1, o1) in inferred.iter().step_by(7).take(25) {
                let steps = r.explain(s1, p1, o1).unwrap().unwrap();
                assert_eq!(steps[0].fact, vec![s1.clone(), p1.clone(), o1.clone()]);
                assert_eq!(steps[0].relation, "triple");
                check_explanation(&r, &steps);
            }
            for c in r.unsatisfiable_classes() {
                check_explanation(&r, &r.explain_unsatisfiable(&c).unwrap().unwrap());
            }
            for i in r.inconsistencies().iter().take(5) {
                check_explanation(&r, &r.explain_inconsistency(i).unwrap().unwrap());
            }
            assert!(
                r.explain(&id(":nothing"), &id(":p"), &id(":x"))
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[test]
fn materialize_marks_inferred_triples() {
    let s = snapshot(
        &[(":A", "rdfs:subClassOf", ":B"), (":x", "rdf:type", ":A")],
        &[],
    );
    let r = reason(&s, Profile::Rdfs);
    let m = r.materialize("materialized").unwrap();
    assert_eq!(m.parent_id(), Some(s.version_id()));
    let inferred = r.inferred();
    assert!(inferred.contains(&(id(":x"), id("rdf:type"), id(":B"))));
    let view = crate::rdf::RdfView::new(&m).unwrap();
    for (a, p, o) in &inferred {
        let attrs = view.annotations(a, p, o, None).expect("materialized");
        assert_eq!(attrs.get(INFERRED_ATTRIBUTE), Some(&Value::Bool(true)));
    }
    let asserted = view
        .annotations(&id(":x"), &id("rdf:type"), &id(":A"), None)
        .unwrap();
    assert!(asserted.is_empty());
    // The diff is exactly the inferred triples; reasoning over the materialization adds nothing.
    let d = crate::diff(&s, &m).unwrap();
    assert_eq!(d.edge_attr_changes.len(), inferred.len());
    let again = reason(&m, Profile::Rdfs);
    assert_eq!(again.triples(), r.triples());
    assert!(again.inferred().is_empty());
    let ttl = crate::rdf::serialize(&m, crate::rdf::Format::Turtle, &crate::rdf::Prefixes::new())
        .unwrap();
    assert!(ttl.contains("attr:inferred true"), "{ttl}");
}

// ---------------------------------------------------------------------------------------------
// Incremental reasoning against fresh reasoning.

const POOL_CLASSES: usize = 5;

/// A random triple over a small vocabulary that exercises most rules.
fn random_triple(rng: &mut Rng) -> (String, String, String) {
    let pick =
        |rng: &mut Rng, items: &[&str]| items[rng.below(items.len() as u64) as usize].to_string();
    let c = |rng: &mut Rng| format!(":C{}", rng.below(POOL_CLASSES as u64));
    let p = |rng: &mut Rng| format!(":p{}", rng.below(4));
    let i = |rng: &mut Rng| format!(":i{}", rng.below(5));
    let r = |rng: &mut Rng| format!(":r{}", rng.below(3));
    let l = |rng: &mut Rng| format!(":l{}", rng.below(3));
    let lit = |rng: &mut Rng| pick(rng, &LITERALS);
    let d = |rng: &mut Rng| pick(rng, &DATATYPES);
    let (s, pr, o): (String, String, String) = match rng.below(26) {
        0 | 1 => (c(rng), "rdfs:subClassOf".into(), c(rng)),
        2 | 3 => (i(rng), "rdf:type".into(), c(rng)),
        4 | 5 => (i(rng), p(rng), i(rng)),
        6 => (p(rng), "rdfs:domain".into(), c(rng)),
        7 => (p(rng), "rdfs:range".into(), c(rng)),
        8 => (p(rng), "rdfs:subPropertyOf".into(), p(rng)),
        9 => {
            let kinds = [
                "owl:TransitiveProperty",
                "owl:SymmetricProperty",
                "owl:FunctionalProperty",
                "owl:InverseFunctionalProperty",
                "owl:IrreflexiveProperty",
                "owl:ObjectProperty",
            ];
            (p(rng), "rdf:type".into(), pick(rng, &kinds))
        }
        10 => (c(rng), "owl:disjointWith".into(), c(rng)),
        11 => (
            i(rng),
            pick(rng, &["owl:sameAs", "owl:differentFrom"]),
            i(rng),
        ),
        12 => (r(rng), "owl:someValuesFrom".into(), c(rng)),
        13 => (r(rng), "owl:onProperty".into(), p(rng)),
        14 => {
            if rng.below(2) == 0 {
                (r(rng), "owl:allValuesFrom".into(), c(rng))
            } else {
                (r(rng), "owl:hasValue".into(), i(rng))
            }
        }
        15 => (
            c(rng),
            pick(rng, &["owl:equivalentClass", "rdfs:subClassOf"]),
            r(rng),
        ),
        16 => (c(rng), "owl:intersectionOf".into(), l(rng)),
        17 => (l(rng), "rdf:first".into(), c(rng)),
        18 => {
            let o = pick(rng, &[":l0", ":l1", ":l2", "rdf:nil"]);
            (l(rng), "rdf:rest".into(), o)
        }
        19 => {
            if rng.below(2) == 0 {
                (p(rng), "owl:inverseOf".into(), p(rng))
            } else {
                (p(rng), "owl:propertyChainAxiom".into(), l(rng))
            }
        }
        20 | 21 => (i(rng), p(rng), lit(rng)),
        22 => (p(rng), "rdfs:range".into(), d(rng)),
        23 => {
            let bounds = ["owl:maxCardinality", "owl:hasValue"];
            (r(rng), pick(rng, &bounds), lit(rng))
        }
        24 => {
            let from = ["owl:someValuesFrom", "owl:allValuesFrom"];
            (r(rng), pick(rng, &from), d(rng))
        }
        _ => match rng.below(5) {
            0 => (i(rng), "owl:sameAs".into(), lit(rng)),
            1 => (d(rng), "rdfs:subClassOf".into(), c(rng)),
            2 => (d(rng), "owl:disjointWith".into(), d(rng)),
            3 => (l(rng), "rdf:first".into(), d(rng)),
            _ => ("rdf:type".into(), "rdfs:subPropertyOf".into(), p(rng)),
        },
    };
    (id(&s), id(&pr), id(&o))
}

/// A triple that uses a property with triples about literals like any other property.
fn random_use(rng: &mut Rng) -> (String, String, String) {
    let special = [
        "owl:differentFrom",
        "owl:differentFrom",
        "owl:sameAs",
        "rdf:type",
    ];
    let special = special[rng.below(4) as usize].to_string();
    let (p, c) = (format!(":p{}", rng.below(4)), format!(":C{}", rng.below(3)));
    let (l, r) = (format!(":l{}", rng.below(3)), format!(":r{}", rng.below(3)));
    let (first, chain) = (
        "rdf:first".to_string(),
        "owl:propertyChainAxiom".to_string(),
    );
    match rng.below(11) {
        0 => (l, first, special),
        1 => (l, first, p),
        2 => (p, chain, l),
        3 => (special, "rdfs:subPropertyOf".into(), p),
        4 => (p, "owl:inverseOf".into(), special),
        5 => (r, "owl:onProperty".into(), special),
        6 => (special, "rdfs:domain".into(), c),
        7 => (special, "rdfs:range".into(), c),
        8 => {
            let other = [&p, "owl:sameAs"][rng.below(2) as usize].to_string();
            let mut pair = [special, other];
            pair.rotate_left(rng.below(2) as usize);
            let [a, b] = pair;
            (a, "owl:propertyDisjointWith".into(), b)
        }
        9 => {
            let other = [&p, "owl:sameAs"][rng.below(2) as usize].to_string();
            ("owl:differentFrom".into(), "owl:sameAs".into(), other)
        }
        _ => {
            let kinds = ["Functional", "Asymmetric", "Transitive", "Irreflexive"];
            let kind = kinds[rng.below(4) as usize];
            (special, "rdf:type".into(), format!("owl:{kind}Property"))
        }
    }
}

/// Literals of a few values, some with several forms, and the datatypes of their values.
const LITERALS: [&str; 13] = [
    "\"0\"^^xsd:nonNegativeInteger",
    "\"1\"^^xsd:nonNegativeInteger",
    "\"01\"^^xsd:integer",
    "\"1.0\"^^xsd:decimal",
    "\"300\"^^xsd:short",
    "\"1\"^^xsd:double",
    "\"one\"^^xsd:integer",
    "\"a\"",
    "\"a\"@en",
    "\"1\"^^xsd:boolean",
    "\"true\"^^xsd:boolean",
    "\"2024-01-01T00:00:00Z\"^^xsd:dateTime",
    "\"x\"^^:unknown",
];
const DATATYPES: [&str; 8] = [
    "xsd:byte",
    "xsd:integer",
    "xsd:decimal",
    "xsd:double",
    "xsd:string",
    "xsd:dateTimeStamp",
    "rdfs:Literal",
    "xsd:anyURI",
];

fn random_ontology(seed: u64, triples: usize) -> Snapshot {
    let mut rng = Rng::new(seed);
    let mut g = Graph::new_multi(true);
    for _ in 0..triples {
        let (s, p, o) = random_triple(&mut rng);
        put(&mut g, &s, &p, &o);
    }
    g.commit("random")
}

fn put(g: &mut Graph, s: &str, p: &str, o: &str) -> bool {
    for n in [s, o] {
        if !g.has_node(n) {
            g.add_node(n).unwrap();
        }
    }
    g.add_parallel_edge(s, o, Some(p), 1, std::iter::empty::<(&str, Value)>())
        .is_ok()
}

/// Every relation of the reasoners' Datalog indexes is equal.
fn assert_same(x: &Reasoner, y: &Reasoner, what: &str) {
    assert_eq!(x.version_id(), y.version_id(), "{what}");
    assert_same_facts(x, y, what);
}

fn assert_same_facts(x: &Reasoner, y: &Reasoner, what: &str) {
    for (name, _) in y.datalog().relations() {
        assert_eq!(
            x.datalog().relation(&name).unwrap(),
            y.datalog().relation(&name).unwrap(),
            "{what}: relation {name}"
        );
    }
    assert_eq!(x.triples(), y.triples(), "{what}");
    assert_eq!(
        x.unsatisfiable_classes(),
        y.unsatisfiable_classes(),
        "{what}"
    );
    assert_eq!(x.inconsistencies(), y.inconsistencies(), "{what}");
    for r in [x, y] {
        let counts = r.counts();
        let counted = [
            counts.triples,
            counts.inferred,
            counts.classes,
            counts.unsatisfiable_classes,
            counts.inconsistencies,
        ];
        let listed = [
            r.triples().len(),
            r.inferred().len(),
            r.classes().len(),
            r.unsatisfiable_classes().len(),
            r.inconsistencies().len(),
        ];
        assert_eq!(counted, listed.map(|n| n as u64), "{what}");
    }
}

/// `changes` between two versions, both ways, lists what `triples`, `unsatisfiable_classes` and
/// `inconsistencies` list for one of them only. Returns the number of changes.
fn assert_changes(a: &Reasoner, b: &Reasoner, what: &str) -> usize {
    fn only<T: Clone + Ord>(of: &[T], not: &[T]) -> Vec<T> {
        let gone = |x: &&T| not.binary_search(x).is_err();
        of.iter().filter(gone).cloned().collect()
    }
    let all = |r: &Reasoner| (r.triples(), r.unsatisfiable_classes(), r.inconsistencies());
    let mut changes = 0;
    for (old, new) in [(a, b), (b, a)] {
        let (was, is) = (all(old), all(new));
        let feed = old.changes(new).unwrap();
        for (side, of, not) in [(&feed.added, &is, &was), (&feed.removed, &was, &is)] {
            assert_eq!(side.triples, only(&of.0, &not.0), "{what}");
            assert_eq!(side.unsatisfiable_classes, only(&of.1, &not.1), "{what}");
            assert_eq!(side.inconsistencies, only(&of.2, &not.2), "{what}");
        }
        assert_eq!(feed.version_id, new.version_id());
        changes += feed.added.unsatisfiable_classes.len() + feed.added.inconsistencies.len();
    }
    changes
}

#[test]
fn incremental_reasoning_equals_fresh_reasoning_on_random_histories() {
    let mut updates = [0u32; 3];
    // Updates that changed the number of facts that are no RDF triples, which they knew.
    let mut counted = 0;
    let mut changes = 0;
    for seed in 0..10u64 {
        for profile in [Profile::Rdfs, Profile::OwlRl] {
            let mut rng = Rng::new(1000 + seed);
            let mut g = Graph::new_multi(true);
            let mut model: Vec<(String, String, String)> = Vec::new();
            for _ in 0..12 {
                let (s, p, o) = random_triple(&mut rng);
                if put(&mut g, &s, &p, &o) {
                    model.push((s, p, o));
                }
            }
            let root = g.commit("root");
            let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
            let mut dynamic = Reasoner::build_with(&root, profile, options).unwrap();
            let mut conservative = Reasoner::build(&root, profile).unwrap();
            let from_root = dynamic.clone();
            from_root.counts();
            let mut tip = root;
            for step in 0..10 {
                let mut g = tip.branch();
                for _ in 0..1 + rng.below(4) {
                    if rng.below(10) < 6 || model.is_empty() {
                        let (s, p, o) = random_triple(&mut rng);
                        if put(&mut g, &s, &p, &o) {
                            model.push((s, p, o));
                        }
                    } else {
                        let (s, p, o) = model.swap_remove(rng.below(model.len() as u64) as usize);
                        g.remove_parallel_edge(&s, &o, &p).unwrap();
                    }
                }
                // A sibling of the next version.
                let mut other = tip.branch();
                let (s, p, o) = random_triple(&mut rng);
                put(&mut other, &s, &p, &o);
                let sibling = dynamic.at(&other.commit("sibling")).unwrap();
                tip = g.commit("step");
                let fresh = Reasoner::build(&tip, profile).unwrap();
                let parents = (dynamic.clone(), conservative.clone());
                dynamic = dynamic.at(&tip).unwrap();
                conservative = conservative.at(&tip).unwrap();
                let known = dynamic.generalized.get();
                counted += u32::from(known.is_some_and(|n| Some(n) != parents.0.generalized.get()));
                let what = format!("seed {seed} {profile:?} step {step}");
                for (old, new) in [
                    (&parents.0, &dynamic),
                    (&parents.1, &conservative),
                    (&sibling, &dynamic),
                    (&from_root, &dynamic),
                    (&sibling, &fresh),
                ] {
                    changes += assert_changes(old, new, &what);
                }
                assert_same(&dynamic, &fresh, &format!("{what} dynamic"));
                assert_same(&conservative, &fresh, &format!("{what} conservative"));
                assert_same(
                    &from_root.at(&tip).unwrap(),
                    &fresh,
                    &format!("{what} from the root"),
                );
                updates[0] += u32::from(dynamic.mode() == UpdateMode::Incremental);
                updates[1] += u32::from(conservative.mode() == UpdateMode::Incremental);
                updates[2] += u32::from(conservative.mode() == UpdateMode::Rebuild);
            }
        }
    }
    // The histories exercise incremental updates under both policies and rebuilds.
    assert!(updates.iter().all(|&n| n > 10), "{updates:?}");
    assert!(
        changes > 50 && counted > 10,
        "{changes} classes and inconsistencies changed, {counted} counts"
    );
}

type Triples = BTreeSet<(String, String, String)>;
/// The triples that a rule derives from the entailed and the asserted ones.
type Naive = fn(&Triples, &Triples) -> Vec<(String, String, String)>;

/// The pairs of a property, without the generalized triples about literals.
fn pairs(of: &Triples, p: &str) -> BTreeSet<(String, String)> {
    let p = id(p);
    let of = of.iter().filter(|t| t.1 == p && !t.0.starts_with('"'));
    of.map(|t| (t.0.clone(), t.2.clone())).collect()
}

fn made(s: &str, p: &str, o: &str) -> (String, String, String) {
    (id(s), id(p), id(o))
}

/// Rules of one's own as Datalog and as plain code.
const OWN: [(&str, Naive); 9] = [
    (
        r#"t(X, e:p0, Z) :- t(X, e:p1, Y), t(Y, e:p2, Z), X != Z, not starts_with(X, "\""),
            not starts_with(Y, "\"")."#,
        |t, _| {
            let (first, second) = (pairs(t, ":p1"), pairs(t, ":p2"));
            let mut out = Vec::new();
            for (x, y) in &first {
                let next = second.iter().filter(|(from, z)| from == y && z != x);
                out.extend(next.map(|(_, z)| made(x, ":p0", z)));
            }
            out
        },
    ),
    (
        r#"t(X, rdf:type, e:C0) :- t(X, e:p1, _), not triple(X, rdf:type, e:C1),
            not starts_with(X, "\"")."#,
        |t, asserted| {
            let not = pairs(asserted, "rdf:type");
            let of = pairs(t, ":p1").into_iter().map(|(x, _)| x);
            of.filter(|x| !not.contains(&(x.clone(), id(":C1"))))
                .map(|x| made(&x, "rdf:type", ":C0"))
                .collect()
        },
    ),
    (
        "t(X, rdf:type, e:C2) :- triple(X, e:p0, _), N = count : { triple(X, e:p0, _) }, N >= 2.",
        |_, asserted| {
            let all = pairs(asserted, ":p0");
            let two = |x: &String| all.iter().filter(|(y, _)| y == x).count() >= 2;
            let of = all.iter().filter(|(x, _)| two(x));
            of.map(|(x, _)| made(x, "rdf:type", ":C2")).collect()
        },
    ),
    (
        r#"reach(X, Y) :- t(X, e:p2, Y), not starts_with(X, "\"").
        reach(X, Z) :- reach(X, Y), t(Y, e:p2, Z), not starts_with(Y, "\"").
        t(X, e:p3, Y) :- reach(X, Y), X != Y."#,
        |t, _| {
            let mut reach = pairs(t, ":p2");
            let edges = reach.clone();
            loop {
                let mut more = Vec::new();
                for (x, y) in &reach {
                    let next = edges.iter().filter(|(from, _)| from == y);
                    more.extend(next.map(|(_, z)| (x.clone(), z.clone())));
                }
                let before = reach.len();
                reach.extend(more);
                if reach.len() == before {
                    break;
                }
            }
            let of = reach.iter().filter(|(x, y)| x != y);
            of.map(|(x, y)| made(x, ":p3", y)).collect()
        },
    ),
    (
        r#"t(e:C3, rdfs:subClassOf, X) :- t(X, rdfs:subClassOf, e:C4), not starts_with(X, "\""),
            not starts_with(X, "_:")."#,
        |t, _| {
            let of = pairs(t, "rdfs:subClassOf").into_iter();
            of.filter(|(x, y)| *y == id(":C4") && !x.starts_with("_:"))
                .map(|(x, _)| made(":C3", "rdfs:subClassOf", &x))
                .collect()
        },
    ),
    (
        // A literal that no graph may hold, and no value of its datatype.
        r#"t(X, e:p0, "\"300\"^^<http://www.w3.org/2001/XMLSchema#byte>") :- t(X, rdf:type, e:C1),
            not starts_with(X, "\"")."#,
        |t, _| {
            let of = pairs(t, "rdf:type").into_iter();
            of.filter(|(_, c)| *c == id(":C1"))
                .map(|(x, _)| made(&x, ":p0", "\"300\"^^xsd:byte"))
                .collect()
        },
    ),
    (
        r#"t(X, owl:sameAs, Y) :- t(X, e:p3, Z), t(Y, e:p3, Z), X < Y, starts_with(Z, "http"),
            not starts_with(X, "\""), not starts_with(Y, "\"")."#,
        |t, _| {
            let all = pairs(t, ":p3");
            let mut out = Vec::new();
            for (x, z) in all.iter().filter(|(_, z)| z.starts_with("http")) {
                let with = all.iter().filter(|(y, other)| other == z && x < y);
                out.extend(with.map(|(y, _)| made(x, "owl:sameAs", y)));
            }
            out
        },
    ),
    (
        // Neither a number nor half a literal is a term.
        r#"t(X, e:p1, N) :- t(X, e:p2, _), N = 5.
        t(X, e:p1, L) :- t(X, e:p2, _), L = concat("\"", X)."#,
        |_, _| Vec::new(),
    ),
    (
        r#"t(X, e:p1, L) :- t(X, e:p2, Y), L = concat(Y, "/x"), starts_with(Y, "http://ex/i"),
            not contains(Y, "/x"), not starts_with(X, "\"")."#,
        |t, _| {
            let of = pairs(t, ":p2").into_iter();
            of.filter(|(_, y)| y.starts_with("http://ex/i") && !y.contains("/x"))
                .map(|(x, y)| made(&x, ":p1", &format!("{y}/x")))
                .collect()
        },
    ),
];

/// A reasoner of the profile alone over the asserted triples and what the rules derive, one after the
/// other until nothing is new.
fn naive_fixpoint(asserted: &Triples, profile: Profile, own: &[usize]) -> Reasoner {
    let mut all = asserted.clone();
    loop {
        let mut g = Graph::new_multi(true);
        for (s, p, o) in &all {
            put(&mut g, s, p, o);
        }
        let r = Reasoner::build(&g.commit(""), profile).unwrap();
        let entailed: Triples = r.triples().into_iter().collect();
        let before = all.len();
        for &i in own {
            let new = OWN[i].1(&entailed, asserted);
            all.extend(new.into_iter().filter(|t| !entailed.contains(t)));
        }
        if all.len() == before {
            return r;
        }
    }
}

#[test]
fn rules_of_ones_own_equal_a_naive_fixpoint_on_random_histories() {
    let (mut more, mut updates, mut rebuilds, mut explained) = (0, 0, 0, 0);
    for seed in 0..(24 / ONE_IN as u64) {
        for profile in [Profile::Rdfs, Profile::OwlRl] {
            let mut rng = Rng::new(7000 + seed);
            let own: Vec<usize> = (0..OWN.len()).filter(|_| rng.below(5) < 2).collect();
            let text: Vec<&str> = own.iter().map(|&i| OWN[i].0).collect();
            let text = format!("@prefix e: <{EX}>.\n{}", text.join("\n"));
            let build = |s: &Snapshot, policy: UpdatePolicy| {
                // Ontologies in which most things are the same entail too much for a test.
                let options = DatalogOptions::new().with_policy(policy);
                let options = options.with_max_facts(4_000);
                Reasoner::build_with_rules(s, &Graphs::default(), profile, &text, options)
            };
            let mut model = Triples::new();
            let mut g = Graph::new_multi(true);
            for _ in 0..14 {
                let (s, p, o) = random_triple(&mut rng);
                if put(&mut g, &s, &p, &o) {
                    model.insert((s, p, o));
                }
            }
            let mut tip = g.commit("root");
            let policies = [UpdatePolicy::Dynamic, UpdatePolicy::Conservative];
            let mut readers = policies.map(|p| build(&tip, p).unwrap());
            for step in 0..6 {
                let what = format!("seed {seed} {profile:?} step {step}\n{text}");
                let naive = naive_fixpoint(&model, profile, &own);
                let plain = Reasoner::build(&tip, profile).unwrap();
                more += usize::from(naive.triples().len() > plain.triples().len());
                let fresh = build(&tip, UpdatePolicy::Dynamic).unwrap();
                for r in readers.iter().chain([&fresh]) {
                    assert_eq!(r.triples(), naive.triples(), "{what}");
                    assert_eq!(r.classes(), naive.classes(), "{what}");
                    assert_eq!(r.subsumptions(), naive.subsumptions(), "{what}");
                    let unsatisfiable = naive.unsatisfiable_classes();
                    assert_eq!(r.unsatisfiable_classes(), unsatisfiable, "{what}");
                    assert_eq!(r.inconsistencies(), naive.inconsistencies(), "{what}");
                    assert_same_facts(r, &fresh, &what);
                }
                for (s, p, o) in fresh.inferred().iter().step_by(7) {
                    let steps = fresh.explain(s, p, o).unwrap().unwrap();
                    let numbered = |s: &ExplanationStep| {
                        let rule = s.rule.as_deref();
                        rule.is_some_and(|r| r.starts_with("rule "))
                    };
                    explained += usize::from(steps.iter().any(numbered));
                    for (i, s) in steps.iter().enumerate() {
                        let mut premises = s.premises.iter();
                        assert!(premises.all(|&p| p > i && p < steps.len()), "{what}");
                    }
                }
                let mut g = tip.branch();
                for _ in 0..1 + rng.below(4) {
                    if rng.below(10) < 6 || model.is_empty() {
                        let (s, p, o) = random_triple(&mut rng);
                        if put(&mut g, &s, &p, &o) {
                            model.insert((s, p, o));
                        }
                    } else {
                        let at = rng.below(model.len() as u64) as usize;
                        let (s, p, o) = model.iter().nth(at).unwrap().clone();
                        g.remove_parallel_edge(&s, &o, &p).unwrap();
                        model.remove(&(s, p, o));
                    }
                }
                tip = g.commit("step");
                let before = readers.clone();
                if let Err(e) = build(&tip, UpdatePolicy::Dynamic) {
                    assert!(matches!(e, crate::Error::LimitExceeded(_)), "{what}: {e}");
                    break;
                }
                readers = readers.map(|r| r.at(&tip).unwrap());
                for (old, new) in before.iter().zip(&readers) {
                    assert_changes(old, new, &what);
                    updates += usize::from(new.mode() == UpdateMode::Incremental);
                    rebuilds += usize::from(new.mode() == UpdateMode::Rebuild);
                }
            }
        }
    }
    assert!(
        more > 20 && updates > 20 && rebuilds > 5 && explained > 20,
        "{more} {updates} {rebuilds} {explained}"
    );
}

fn with_rules(s: &Snapshot, rules: &str) -> crate::Result<Reasoner> {
    let rules = format!("@prefix e: <{EX}>.\n{rules}");
    let (graphs, options) = (Graphs::default(), DatalogOptions::new());
    Reasoner::build_with_rules(s, &graphs, Profile::OwlRl, &rules, options)
}

#[test]
fn rules_of_ones_own_have_names_in_explanations_and_count_in_materializations() {
    let s = snapshot(
        &[
            (":a", ":parent", ":b"),
            (":b", ":brother", ":c"),
            (":uncle", "rdfs:domain", ":Nephew"),
        ],
        &[],
    );
    let rules = r#"
        kin(X, Z) :- t(X, e:parent, Y), t(Y, e:brother, Z).
        @rule "uncle" t(X, e:uncle, Z) :- kin(X, Z).
        t(e:a, e:note, "\"x\"")."#;
    let r = with_rules(&s, rules).unwrap();
    let steps = r.explain(&id(":a"), &id("rdf:type"), &id(":Nephew"));
    let steps = steps.unwrap().unwrap();
    let names = |steps: &Explanation| -> Vec<(String, Option<String>)> {
        let name = |s: &ExplanationStep| s.rule.as_deref().map(str::to_owned);
        let of = steps.iter();
        of.map(|s| (s.relation.to_string(), name(s))).collect()
    };
    let step = |relation: &str, rule: Option<&str>| (relation.to_owned(), rule.map(str::to_owned));
    let mut found = names(&steps);
    assert_eq!(found[0], step("triple", Some("prp-dom")));
    found.sort();
    let mut expected = [
        step("triple", Some("prp-dom")),
        step("triple", None),
        step("triple", Some("uncle")),
        step("kin", Some("rule 1")),
        step("triple", None),
        step("triple", None),
    ];
    expected.sort();
    assert_eq!(found, expected);
    let note = r.explain(&id(":a"), &id(":note"), "\"x\"");
    let note = note.unwrap().unwrap();
    assert_eq!(names(&note), [step("triple", Some("rule 3"))]);
    assert_eq!(note[0].kind, ExplanationKind::Axiom);
    let written = r.materialize("").unwrap();
    let plain = Reasoner::build(&written, Profile::OwlRl).unwrap();
    assert_eq!(plain.triples(), r.triples());
    assert!(plain.contains(&id(":a"), &id(":uncle"), &id(":c")));
    // What rules read as `t` and as `triple` is one assertion.
    let both =
        "a(X) :- t(X, e:parent, _). b(X) :- triple(X, e:parent, _). t(X, e:q, X) :- a(X), b(X).";
    let r = with_rules(&s, both).unwrap();
    let steps = r.explain(&id(":a"), &id(":q"), &id(":a")).unwrap().unwrap();
    let found: Vec<_> = steps
        .iter()
        .map(|s| (&*s.relation, &s.premises[..]))
        .collect();
    let expected: [(&str, &[usize]); 4] = [
        ("triple", &[1, 2]),
        ("a", &[3]),
        ("b", &[3]),
        ("triple", &[]),
    ];
    assert_eq!(found, expected);
    assert_eq!(steps[3].kind, ExplanationKind::Asserted);
    // Other rules are another index.
    let other = with_rules(&s, "").unwrap();
    let error = r.changes(&other).unwrap_err().to_string();
    assert!(error.contains("different rules of one's own"), "{error}");
}

#[test]
fn rules_of_ones_own_that_cannot_stand_are_errors_at_their_place() {
    let s = snapshot(&[(":a", ":p", ":b")], &[]);
    let start = format!("@prefix e: <{EX}>.\n").len();
    let stratified = "not stratifiable";
    for (rules, place, message) in [
        ("node(X) :- t(X, _, _).", "node", "not for rules"),
        (
            "triple(X, e:q, Y) :- t(X, e:p, Y).",
            "triple",
            "not for rules",
        ),
        ("t(X, e:q, X) :- ptype(X, _).", "ptype", "not for rules"),
        ("t(X, e:q, X) :- quad(X, _, _, _).", "quad", "not for rules"),
        (
            r#"t(X, "_:b", X) :- t(X, _, _)."#,
            "\"_:b\"",
            "the predicate",
        ),
        (
            r#"t("\"l\"", e:q, X) :- t(X, _, _)."#,
            r#""\"l"#,
            "the subject",
        ),
        ("t(X, e:q, 5) :- t(X, _, _).", "5", "the object"),
        (
            "t(e:a, e:q, e:b) :- not triple(e:a, e:p, 1).",
            "1",
            "the object",
        ),
        (
            r#"t(X, e:q, X) :- triple(X, "_:b", _)."#,
            "\"_:b\"",
            "the predicate",
        ),
        (
            "t(e:a, e:q, e:b) :- not t(e:a, e:p, true).",
            "true",
            "true is not",
        ),
        (
            r#"t(X, e:q, X) :- triple(X, _, _), N = count : { t(X, _, "half") }, N < 1."#,
            "\"half\"",
            "RDF term",
        ),
        ("t(X, e:q, Y) :- t(X, _, _).", "Y", "Y"),
        (
            r#"@rule "cax-sco" t(X, e:q, X) :- t(X, _, _)."#,
            "\"cax",
            "the name",
        ),
        (
            r#"@rule "rule 7" t(X, e:q, X) :- t(X, _, _)."#,
            "\"rule 7",
            "the name",
        ),
        (
            "@rule t(X, e:q, X) :- t(X, _, _).",
            "t(X",
            "the name of the rule in quotes",
        ),
        ("@base e:x.", "@base", "@prefix or @rule"),
        (
            "t(X, e:q, X) :- t(X, _, _), not t(X, e:r, _).",
            "",
            stratified,
        ),
        (
            "t(X, e:q, X) :- t(X, _, _), N = count : { t(X, _, _) }, N > 1.",
            "",
            stratified,
        ),
    ] {
        match with_rules(&s, rules) {
            Err(crate::Error::QuerySyntax {
                message: found,
                position,
            }) => {
                assert!(found.contains(message), "{rules}: {found}");
                let range = start..start + rules.len();
                assert!(range.contains(&position), "{rules}: {position}");
                if !place.is_empty() {
                    assert_eq!(position - start, rules.find(place).unwrap(), "{rules}");
                }
            }
            other => panic!("{rules}: {:?}", other.map(|r| r.triples())),
        }
    }
    // The node ID of the number is a term, and a literal can be the subject of a generalized triple.
    let one = r#""\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>""#;
    let rules = format!(
        "t(e:a, e:missing, e:one) :- not triple(e:a, e:p, {one}). mine(X) :- t({one}, _, X)."
    );
    for (object, missing) in [("\"1\"^^xsd:integer", false), ("\"2\"^^xsd:integer", true)] {
        let r = with_rules(&snapshot(&[(":a", ":p", object)], &[]), &rules).unwrap();
        assert_eq!(r.contains(&id(":a"), &id(":missing"), &id(":one")), missing);
        assert_eq!(r.datalog().count("mine").unwrap() == 0, missing);
    }
    // Negation over what no rule for triples derives is fine.
    let rules = "last(X) :- triple(_, _, X), not triple(X, _, _).
        t(X, rdf:type, e:Last) :- last(X).";
    let r = with_rules(&s, rules).unwrap();
    assert!(r.contains(&id(":b"), &id("rdf:type"), &id(":Last")));
    // The names of the relations of both profiles are taken.
    for profile in [Profile::Rdfs, Profile::OwlRl] {
        let r = Reasoner::build(&s, profile).unwrap();
        for (name, _) in r.datalog().relations().iter().filter(|r| &*r.0 != "t") {
            assert!(RELATIONS.contains(&&**name), "{name}");
            for rule in [
                format!("{name}(X) :- t(X, _, _)."),
                format!("mine(X) :- t(X, _, _), {name}(X)."),
            ] {
                // The clauses of the snapshot may be read, but not derived.
                if **name == *"triple" && rule.starts_with("mine") {
                    continue;
                }
                let error = with_rules(&s, &rule).map(|_| ()).unwrap_err().to_string();
                assert!(error.contains("not for rules"), "{rule}: {error}");
            }
        }
    }
}

/// Rules that read the types and the differences of literals have what table 8 says to the letter,
/// also after changes, unless two different literals are the same.
#[test]
fn rules_of_ones_own_read_literals_like_the_letter() {
    let programs = [
        "mine(X, D) :- triple(X, _, V), t(V, rdf:type, D).",
        "mine(X) :- triple(X, _, V), t(V, rdf:type, xsd:integer).
         t(X, rdf:type, e:C1) :- mine(X).",
        "mine(V) :- triple(_, _, V), not t(V, rdf:type, xsd:decimal).",
        "mine(V, D) :- t(V, P, D), triple(_, _, V), P = rdf:type.",
        "mine(P) :- t(_, P, V), starts_with(V, \"\\\"\"), P != owl:differentFrom.",
        "mine(X, N) :- triple(X, _, _),
             N = count : { triple(X, _, V), t(V, P, W), P != owl:differentFrom }.",
        "mine(V, W) :- triple(X, _, V), triple(X, _, W), t(V, owl:differentFrom, W).",
        "mine(V, W) :- triple(_, _, V), triple(_, _, W), not t(V, owl:differentFrom, W).",
        "asked(owl:differentFrom). asked(owl:sameAs).
         mine(V, P, W) :- asked(P), t(V, P, W), starts_with(V, \"\\\"\").",
        "mine(V, U) :- t(V, owl:differentFrom, W), t(W, owl:differentFrom, U),
             t(V, rdf:type, xsd:integer), V != U.",
        "value(V) :- triple(_, _, V).
         mine(V, W) :- value(V), value(W), t(V, owl:differentFrom, W).",
        "odd(V) :- triple(_, _, V), not t(V, rdf:type, xsd:decimal).
         mine(V, W) :- odd(V), t(V, owl:differentFrom, W).",
        "t(X, e:p1, L) :- triple(X, rdf:type, _),
             L = concat(\"\\\"7\\\"^^<\", xsd:byte, \">\").
         mine(V, W) :- t(X, e:p1, V), t(X, _, W), t(V, owl:differentFrom, W).",
    ];
    let text = rules::program(Profile::OwlRl, true).text;
    let kept = text.lines().filter(|c| !c.starts_with("typed("));
    let letter = [
        "typed(D) :- datatype(D).",
        "t(X, owl:differentFrom, Y) :- literal(X, V), literal(Y, W), V != W.",
        "",
    ];
    let letter = kept.chain(letter).collect::<Vec<_>>().join("\n");
    let mut compared = vec![0; programs.len()];
    for seed in 0..24 / ONE_IN as u64 {
        let mut rng = Rng::new(9400 + seed);
        let mut triples: Vec<_> = (0..6).map(|_| random_triple(&mut rng)).collect();
        for i in 0..4 {
            let literal = LITERALS[rng.below(LITERALS.len() as u64) as usize];
            triples.push(made(&format!(":i{}", i % 2), ":p0", literal));
        }
        let mut g = Graph::new_multi(true);
        for (s, p, o) in &triples {
            put(&mut g, s, p, o);
        }
        let first = g.commit("");
        let mut g = first.branch();
        let (s, p, o) = &triples[rng.below(triples.len() as u64) as usize];
        g.remove_parallel_edge(s, o, p).unwrap();
        put(&mut g, &id(":i0"), &id(":p1"), "\"other\"");
        let second = g.commit("");
        for (program, compared) in programs.iter().zip(&mut compared) {
            let own = format!("@prefix e: <{EX}>.\n{program}");
            let mut readers = Vec::new();
            for s in [&first, &second] {
                let what = format!("seed {seed}: {program}");
                let options = DatalogOptions::new().with_max_facts(20_000);
                let (all, ..) = compile_with_own(&letter, &own, RELATIONS).unwrap();
                let all = match Datalog::build_on(s, &Graphs::default(), all, options) {
                    Err(crate::Error::LimitExceeded(_)) => break,
                    all => all.unwrap(),
                };
                if all.count("clash").unwrap() > 0 {
                    break;
                }
                readers = if readers.is_empty() {
                    let of = [UpdatePolicy::Dynamic, UpdatePolicy::Conservative];
                    of.map(|policy| {
                        let options = options.with_policy(policy);
                        let (graphs, owl) = (Graphs::default(), Profile::OwlRl);
                        Reasoner::build_with_rules(s, &graphs, owl, &own, options).unwrap()
                    })
                    .into()
                } else {
                    readers
                        .iter()
                        .map(|r: &Reasoner| r.at(s).unwrap())
                        .collect()
                };
                for r in &readers {
                    let mine = r.datalog().relation("mine").unwrap();
                    assert_eq!(mine, all.relation("mine").unwrap(), "{what}");
                    assert_like_the_letter(r, &all, &what);
                    *compared += usize::from(!mine.is_empty());
                }
            }
        }
    }
    assert!(compared.iter().all(|n| *n > 12 / ONE_IN), "{compared:?}");
}

/// A rule that binds both literals asks for the pairs of one subject, not for those of the graph.
#[test]
fn a_rule_that_compares_two_literals_asks_for_no_other_pairs() {
    let mut g = Graph::new_multi(true);
    for i in 0..200 {
        for k in 0..2 {
            let value = format!("\"{i} {k}\"");
            put(&mut g, &id(&format!(":s{i}")), &id(":p"), &value);
        }
    }
    let s = g.commit("");
    let pairs = |rules: &str| {
        let r = with_rules(&s, rules).unwrap();
        let triples = r.datalog().relation("t").unwrap();
        let of = triples
            .iter()
            .filter(|t| t[1].as_str() == Some(&*id("owl:differentFrom")));
        of.count()
    };
    let compare = "mine(X) :- triple(X, e:p, V), triple(X, e:p, W), t(V, owl:differentFrom, W).";
    assert_eq!(pairs(compare), 400);
    let through_a_name = "val(X, V) :- triple(X, e:p, V).
        mine(X) :- val(X, V), val(X, W), t(V, P, W), P = owl:differentFrom.";
    assert_eq!(pairs(through_a_name), 400);
    // Rules for any predicate do not ask for them, nor do those that say that they do not mean them.
    for rules in [
        "mine(X, Y) :- t(X, _, Y).",
        "mine(X, Y) :- t(X, P, Y), t(Y, P, X), P != rdf:type.",
        "mine(X, N) :- triple(X, _, _), N = count : { triple(X, _, V), t(V, _, W) }.",
        "mine(X, Y) :- t(X, P, Y), P != owl:differentFrom.",
        "mine(X, Y) :- t(X, P, Y), not starts_with(X, \"\\\"\").",
        "mine(X, Y) :- t(X, P, Y), t(P, rdf:type, e:Link).",
        "mine(X) :- t(X, _, _). mine(X) :- t(_, _, X).",
    ] {
        assert_eq!(pairs(rules), 0, "{rules}");
    }
}

#[test]
fn changes_after_one_triple_read_little_of_many_entailments() {
    use crate::graph::work::{DIFF_WORK, take};
    let mut g = Graph::new_multi(true);
    for i in 1..500 {
        let (class, above) = (id(&format!(":C{i}")), id(&format!(":C{}", i / 2)));
        put(&mut g, &class, &id("rdfs:subClassOf"), &above);
    }
    for i in 0..2_000 {
        put(
            &mut g,
            &id(&format!(":i{i}")),
            &id("rdf:type"),
            &id(&format!(":C{}", i % 500)),
        );
    }
    let base = g.commit("a tree of classes with instances");
    let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
    for profile in [Profile::Rdfs, Profile::OwlRl] {
        let r = Reasoner::build_with(&base, profile, options).unwrap();
        let before = r.counts();
        let mut w = r.snapshot().branch();
        put(&mut w, &id(":new"), &id("rdf:type"), &id(":C100"));
        take(&DIFF_WORK);
        let next = r.at(&w.commit("one instance")).unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        // The update has counted what it changed, so nobody has to read all triples again.
        let read = take(&DIFF_WORK);
        assert!(
            0 < read && read < 2_000,
            "read {read} of {} facts",
            r.fact_count()
        );
        assert!(next.generalized.get().is_some());
        let inferred = next.counts().inferred;
        assert!(before.inferred < inferred && inferred == next.inferred().len() as u64);
        let mut other = r.snapshot().branch();
        other
            .remove_parallel_edge(&id(":i7"), &id(":C7"), &id("rdf:type"))
            .unwrap();
        let other = r.at(&other.commit("one instance less")).unwrap();
        for (a, b) in [(&r, &next), (&next, &r), (&other, &next)] {
            take(&DIFF_WORK);
            let feed = a.changes(b).unwrap();
            let read = take(&DIFF_WORK);
            assert!(!feed.added.triples.is_empty() || !feed.removed.triples.is_empty());
            assert!(read < 2_000, "read {read} of {} facts", r.fact_count());
        }
        assert!(r.fact_count() > 10_000);
    }
}

/// The names of the graphs in the tests of selections (`None` is the default graph).
fn graph_name(i: usize) -> Option<String> {
    [None, Some(id(":g1")), Some(id(":g2")), Some("_:g3".into())][i].clone()
}

fn selection(graphs: &[usize]) -> Graphs {
    let names: Vec<_> = graphs.iter().map(|&i| graph_name(i)).collect();
    Graphs::union(names.iter().map(Option::as_deref)).unwrap()
}

#[test]
fn selected_graphs_are_reasoned_over_as_one_graph() {
    let selections: [&[usize]; 6] = [&[0], &[1], &[3], &[2, 0], &[1, 2, 3], &[0, 1, 2, 3]];
    let policies = [UpdatePolicy::Dynamic, UpdatePolicy::Conservative];
    let key = |i: usize, p: &str| edge_key(p, graph_name(i).as_deref());
    let mut modes = [[0u32; 2]; 2];
    // (Half of them, at least, for both profiles.)
    let seeds = 8 / ONE_IN.min(2);
    for seed in 0..seeds as u64 {
        let profile = [Profile::OwlRl, Profile::Rdfs][usize::from(seed % 4 == 3)];
        let mut rng = Rng::new(451 + seed);
        let mut model: Vec<(usize, String, String, String)> = Vec::new();
        let mut tip = Graph::new_multi(true).commit("root");
        let mut reasoners = selections.map(|graphs| {
            policies.map(|policy| {
                let options = DatalogOptions::new().with_policy(policy);
                Reasoner::build_on(&tip, &selection(graphs), profile, options).unwrap()
            })
        });
        for step in 0..8 {
            let mut g = tip.branch();
            for _ in 0..if step == 0 { 60 } else { 1 + rng.below(4) } {
                if step == 0 || rng.below(10) < 6 {
                    let (s, p, o) = random_triple(&mut rng);
                    let i = rng.below(4) as usize;
                    if put(&mut g, &s, &key(i, &p), &o) {
                        model.push((i, s, p, o));
                    }
                } else if !model.is_empty() {
                    let at = rng.below(model.len() as u64) as usize;
                    let (i, s, p, o) = model.swap_remove(at);
                    g.remove_parallel_edge(&s, &o, &key(i, &p)).unwrap();
                }
            }
            tip = g.commit("step");
            for (graphs, reasoners) in selections.iter().zip(&mut reasoners) {
                // The same triples as the default graph of another snapshot.
                let mut one = Graph::new_multi(true);
                for (_, s, p, o) in model.iter().filter(|t| graphs.contains(&t.0)) {
                    put(&mut one, s, p, o);
                }
                let one = reason(&one.commit(""), profile);
                for (r, modes) in reasoners.iter_mut().zip(&mut modes) {
                    *r = r.at(&tip).unwrap();
                    let what = format!("seed {seed} step {step} {:?} {:?}", r.graphs(), r.policy());
                    assert_same_facts(r, &one, &what);
                    assert_eq!(r.inferred(), one.inferred(), "{what}");
                    modes[usize::from(r.mode() == UpdateMode::Rebuild)] += 1;
                }
            }
        }
        // What is inferred goes to the graph that is read, or to the one that is given.
        for (graphs, [r, _]) in selections.iter().zip(&reasoners) {
            let one = graphs.len() == 1;
            assert_eq!(r.materialize("").is_ok(), one, "{graphs:?}");
            for target in 0..4 {
                let name = graph_name(target);
                let m = r.materialize_into(name.as_deref(), "inferred").unwrap();
                if one && graphs.contains(&target) {
                    let same = r.materialize("inferred").unwrap();
                    assert_eq!(same.content_digest(), m.content_digest());
                }
                let (before, after) = (RdfView::new(&tip).unwrap(), RdfView::new(&m).unwrap());
                let mut expected = before.quads().len();
                for (s, p, o) in r.inferred() {
                    let given = before.annotations(&s, &p, &o, name.as_deref());
                    expected += usize::from(given.is_none());
                    let now = after.annotations(&s, &p, &o, name.as_deref()).unwrap();
                    assert_eq!(now.is_empty(), given.is_some());
                }
                assert_eq!(after.quads().len(), expected);
                if graphs.contains(&target) {
                    assert!(r.at(&m).unwrap().inferred().is_empty());
                }
            }
        }
    }
    let [dynamic, conservative] = modes;
    let least = 50 * seeds as u32 / 8;
    assert!(
        dynamic[0] > 4 * least && conservative.iter().all(|n| *n > least),
        "{modes:?}"
    );
}

/// The conservative policy asks what a commit takes from the union of the graphs, not from one of them.
#[test]
fn a_triple_leaves_a_union_with_the_last_graph_that_has_it() {
    use crate::shacl::{Shapes, Validator};
    let names = [None, Some("urn:g"), Some("urn:h"), Some("urn:other")];
    let graphs = Graphs::union(names[..3].iter().copied()).unwrap();
    let everything =
        "PREFIX sh: <http://www.w3.org/ns/shacl#> <urn:S> sh:targetNode <urn:a> ; sh:closed true .";
    let shapes = Shapes::parse(everything, crate::rdf::Format::Turtle, None).unwrap();
    // Updates after which nothing is gone although a graph has lost a triple, and rebuilds for a triple
    // that a later commit has brought back.
    let (mut withdrawn, mut restored) = (0, 0);
    for seed in 0..40 {
        let mut rng = Rng::new(480 + seed);
        let mut g = Graph::new_multi(true);
        let mut quads: BTreeSet<[&str; 3]> = BTreeSet::new();
        let mut versions: Vec<(Snapshot, BTreeSet<[&str; 3]>)> = Vec::new();
        for _ in 0..8 {
            for _ in 0..1 + rng.below(3) {
                let mut pick = |from: [&'static str; 2]| from[rng.below(2) as usize];
                let (p, o) = (pick(["urn:p", "urn:q"]), pick(["urn:b", "urn:c"]));
                let graph = names[rng.below(4) as usize];
                let quad = [p, o, graph.unwrap_or_default()];
                if quads.insert(quad) {
                    put(&mut g, "urn:a", &edge_key(p, graph), o);
                } else {
                    quads.remove(&quad);
                    g.remove_parallel_edge("urn:a", o, &edge_key(p, graph))
                        .unwrap();
                }
            }
            let selected = quads.iter().filter(|q| q[2] != "urn:other").copied();
            versions.push((g.commit("step"), selected.collect()));
        }
        let union =
            |v: usize| -> BTreeSet<_> { versions[v].1.iter().map(|q| (q[0], q[1])).collect() };
        for (i, (old, of_old)) in versions.iter().enumerate() {
            let options = DatalogOptions::new();
            let reasoner = Reasoner::build_on(old, &graphs, Profile::Rdfs, options).unwrap();
            let validator =
                Validator::build_on(old, &graphs, &shapes, UpdatePolicy::Conservative).unwrap();
            for (j, (new, of_new)) in versions.iter().enumerate().skip(i + 1) {
                let first = (i + 1..=j).find(|&v| !union(v - 1).is_subset(&union(v)));
                let (r, v) = (reasoner.at(new).unwrap(), validator.at(new).unwrap());
                let found = [
                    (r.mode(), r.stats().reason.clone(), r.stats().changed_facts),
                    (
                        v.mode(),
                        v.stats().reason.clone(),
                        v.stats().changed_triples,
                    ),
                ];
                let what = format!("seed {seed}, from {i} to {j}");
                for (mode, reason, changed) in found {
                    let changes = union(i).symmetric_difference(&union(j)).count() as u64;
                    assert_eq!(changed, changes, "{what}");
                    match first {
                        None => {
                            assert_eq!((mode, reason), (UpdateMode::Incremental, None), "{what}")
                        }
                        Some(at) => {
                            let version = format!("in version {} ", versions[at].0.version_id());
                            assert_eq!(mode, UpdateMode::Rebuild, "{what}");
                            assert!(reason.unwrap().contains(&version), "{what}");
                        }
                    }
                }
                withdrawn += u32::from(first.is_none() && !of_old.is_subset(of_new));
                restored += u32::from(first.is_some() && union(i).is_subset(&union(j)));
            }
        }
    }
    assert!(withdrawn > 50 && restored > 50, "{withdrawn} {restored}");
}

#[test]
fn commits_to_other_graphs_change_nothing() {
    let mut g = Graph::new_multi(true);
    put(
        &mut g,
        &id(":A"),
        &edge_key(&id("rdfs:subClassOf"), Some("urn:onto")),
        &id(":B"),
    );
    put(&mut g, &id(":x"), &id("rdf:type"), &id(":A"));
    let v1 = g.commit("v1");
    let onto = Graphs::named("urn:onto").unwrap();
    let r = Reasoner::build_on(&v1, &onto, Profile::OwlRl, DatalogOptions::new()).unwrap();
    assert!(r.is_subclass(&id(":A"), &id(":B")));
    assert!(!holds(&r, (":x", "rdf:type", ":A")));
    // Not even a removal, under the conservative policy.
    g.remove_parallel_edge(&id(":x"), &id(":A"), &id("rdf:type"))
        .unwrap();
    put(&mut g, &id(":B"), &id("rdfs:subClassOf"), &id(":C"));
    let r = r.at(&g.commit("v2")).unwrap();
    assert_eq!(
        (r.mode(), r.stats().changed_facts),
        (UpdateMode::Incremental, 0)
    );
    assert!(!r.is_subclass(&id(":A"), &id(":C")));
    // A graph that no version had so far.
    let later = Graphs::union([Some("urn:onto"), Some("urn:later")]).unwrap();
    let r = Reasoner::build_on(r.snapshot(), &later, Profile::OwlRl, DatalogOptions::new());
    let mut g = r.as_ref().unwrap().snapshot().branch();
    put(
        &mut g,
        &id(":B"),
        &edge_key(&id("rdfs:subClassOf"), Some("urn:later")),
        &id(":C"),
    );
    let r = r.unwrap().at(&g.commit("v3")).unwrap();
    assert!(r.mode() == UpdateMode::Incremental && r.is_subclass(&id(":A"), &id(":C")));
    let e = r.materialize("").unwrap_err();
    assert!(e.to_string().contains("several graphs"), "{e}");
    assert!(r.materialize_into(Some("no graph"), "").is_err());
}

#[test]
fn a_new_literal_is_not_compared_with_every_node() {
    let node = |i: usize| id(&format!(":i{i}"));
    let mut g = Graph::new_multi(true);
    for i in 0..500 {
        put(&mut g, &node(i), RDF_TYPE, &id(":C"));
        put(
            &mut g,
            &node(i),
            &id(":age"),
            &id(&format!("\"{}\"^^xsd:integer", i % 90)),
        );
    }
    let r = Reasoner::build_with(
        &g.commit("ages"),
        Profile::OwlRl,
        DatalogOptions::new().with_policy(UpdatePolicy::Dynamic),
    )
    .unwrap();
    put(&mut g, &node(0), &id(":age"), &id("\"100\"^^xsd:integer"));
    let older = g.commit("another age");
    let r = r.at(&older).unwrap();
    assert_eq!(r.stats().mode, UpdateMode::Incremental, "{:?}", r.stats());
    assert!(r.stats().work < 200, "{:?}", r.stats());
    let entailed = r.triples();
    assert_eq!(entailed, reason(&older, Profile::OwlRl).triples());
}

#[test]
fn an_ontology_may_double_in_an_update_but_not_fall_apart() {
    // A binary tree of classes, every one with a member.
    let grow = |g: &mut Graph, classes: std::ops::Range<usize>| {
        for i in classes {
            add(g, &format!(":x{i}"), "rdf:type", &format!(":C{i}"));
            if i > 1 {
                add(
                    g,
                    &format!(":C{i}"),
                    "rdfs:subClassOf",
                    &format!(":C{}", i / 2),
                );
            }
        }
    };
    let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
    for profile in [Profile::Rdfs, Profile::OwlRl] {
        let mut g = Graph::new_multi(true);
        grow(&mut g, 1..128);
        let r = Reasoner::build_with(&g.commit("half"), profile, options).unwrap();
        // A fresh reasoner has to derive the other half as well.
        grow(&mut g, 128..256);
        let r = r.at(&g.commit("whole")).unwrap();
        assert_eq!(r.mode(), UpdateMode::Incremental, "{:?}", r.stats());
        assert_same(&r, &reason(r.snapshot(), profile), "doubled");
        // Without the links near the root, most of what followed from the tree is gone.
        for i in 2..64 {
            let (class, above) = (id(&format!(":C{i}")), id(&format!(":C{}", i / 2)));
            g.remove_parallel_edge(&class, &above, &id("rdfs:subClassOf"))
                .unwrap();
        }
        let r = r.at(&g.commit("pieces")).unwrap();
        let reason_given = r.stats().reason.clone().unwrap();
        assert!(
            reason_given.starts_with("deleting facts of a recursive relation"),
            "{reason_given}"
        );
        assert_same(&r, &reason(r.snapshot(), profile), "fallen apart");
    }
}

#[test]
fn moves_are_checked_and_leave_the_reasoner_unchanged() {
    let s = snapshot(&[(":A", "rdfs:subClassOf", ":B")], &[]);
    let r = reason(&s, Profile::OwlRl);
    let other = snapshot(&[(":A", "rdfs:subClassOf", ":B")], &[]);
    assert!(matches!(r.at(&other), Err(crate::Error::UnrelatedLineage)));
    let foreign = r.changes(&reason(&other, Profile::OwlRl));
    assert!(matches!(foreign, Err(crate::Error::UnrelatedLineage)));
    let named = Graphs::named("urn:g").unwrap();
    let options = DatalogOptions::new();
    for other in [
        reason(&s, Profile::Rdfs),
        Reasoner::build_on(&s, &named, Profile::OwlRl, options).unwrap(),
    ] {
        let e = r.changes(&other).unwrap_err();
        assert!(
            matches!(&e, crate::Error::IndexMismatch(m) if m.contains("profiles")),
            "{e}"
        );
    }
    let mut g = s.branch();
    add(&mut g, ":B", "rdfs:subClassOf", ":C");
    let child = g.commit("child");
    let moved = r.at(&child).unwrap();
    assert_eq!(moved.mode(), UpdateMode::Incremental);
    assert!(matches!(
        moved.at(&s),
        Err(crate::Error::NotDescendant { .. })
    ));
    assert!(!r.is_subclass(&id(":A"), &id(":C")) && moved.is_subclass(&id(":A"), &id(":C")));
    assert!(r.at(&s).unwrap().version_id() == s.version_id());
    // Snapshots that do not hold RDF are refused.
    let mut simple = Graph::directed();
    simple.add_node("a").unwrap();
    assert!(Reasoner::build(&simple.commit(""), Profile::Rdfs).is_err());
    assert_eq!(Profile::from_name("OWL-RL"), Some(Profile::OwlRl));
    assert_eq!(Profile::from_name("owl"), None);
}

// ---------------------------------------------------------------------------------------------
// Alignment.

#[test]
fn normalization_and_isub_follow_their_definitions() {
    assert_eq!(
        normalize("HIVInfection_of-the Liver2"),
        "hiv infection of the liver 2"
    );
    assert_eq!(normalize("KamidoRulo"), "kamido rulo");
    assert_eq!(normalize("  KAMIDO  RULO "), "kamido rulo");
    assert_eq!(isub("", ""), 1.0);
    assert_eq!(isub("abc", ""), 0.0);
    assert_eq!(isub("kamido", "kamido"), 1.0);
    // Hand-computed: common "kamido" (6 of 10 + 10 characters), no common prefix,
    // dissimilarity 0.16 / 0.856.
    assert!((isub("feta kamido", "rulo kamido") - (1.6 - 0.16 / 0.856) / 2.0).abs() < 1e-12);
    // Common "debe", Winkler prefix 4, dissimilarity 5/37: (2/3 - 5/37 + 2/15 + 1) / 2.
    assert!((isub("debezi", "debeiz") - 30.8 / 37.0).abs() < 1e-12);
    assert!(isub("kamido", "zuneba") < 0.5);
}

fn labelled(classes: &[(&str, &str)], edges: &[(&str, &str)], props: &[(&str, &str)]) -> Snapshot {
    let mut g = Graph::new_multi(true);
    for (c, label) in classes {
        add(&mut g, c, "rdf:type", "owl:Class");
        add(&mut g, c, "rdfs:label", &format!("\"{label}\""));
    }
    for (c, d) in edges {
        add(&mut g, c, "rdfs:subClassOf", d);
    }
    for (p, label) in props {
        add(&mut g, p, "rdf:type", "owl:ObjectProperty");
        add(&mut g, p, "rdfs:label", &format!("\"{label}\""));
    }
    g.commit("")
}

#[test]
fn lexical_scores_follow_their_definition() {
    let score = |x: &str, y: &str| {
        let (a, b) = (
            labelled(&[(":a", x)], &[], &[]),
            labelled(&[(":b", y)], &[], &[]),
        );
        let options = AlignOptions::new()
            .with_threshold(0.0)
            .with_structural(false);
        let found = align(&a, &b, &options).unwrap();
        (found[0].confidence, found[0].matcher.clone())
    };
    // A token of both names weighs 1/√2, a token of one name 1.
    let half = 0.5f64.sqrt();
    for (x, y, expected, matcher) in [
        ("Red Car", "blue car", half / (1.0 + half), "lexical"),
        // One direction is 1, the other the weight of the shared tokens.
        (
            "Red Car",
            "Car",
            (1.0 + half / (1.0 + half)) / 2.0,
            "lexical",
        ),
        // A typo matches with its ISUB similarity, weighted like a token of one name.
        (
            "Debezi Car",
            "Debeiz Car",
            (isub("debezi", "debeiz") + half) / (1.0 + half),
            "lexical",
        ),
        // Stop words are no tokens; whole names are compared only if nothing else is left.
        ("The Car of the Year", "Car, Year", 1.0, "lexical"),
        ("Of the", "Of them", isub("of the", "of them"), "lexical"),
        ("Red Car", "redCar", 1.0, "label"),
    ] {
        let (confidence, found) = score(x, y);
        assert!(
            (confidence - expected).abs() < 1e-12 && found == matcher,
            "{x} / {y}: {confidence} ({found}), not {expected}"
        );
    }
}

#[test]
fn alignment_breaks_ties_by_iri_and_is_deterministic() {
    let a = labelled(&[(":a2", "Kamido"), (":a1", "Kamido")], &[], &[]);
    let b = labelled(
        &[(":b2", "Rulo"), (":b1", "Rulo"), (":b3", "kamido")],
        &[],
        &[],
    );
    let found = align(&a, &b, &AlignOptions::new()).unwrap();
    let pairs: Vec<(String, String, &str)> = found
        .iter()
        .map(|c| (c.source.clone(), c.target.clone(), c.matcher.as_str()))
        .collect();
    assert_eq!(pairs, vec![(id(":a1"), id(":b3"), "label")]);
    assert_eq!(found[0].confidence, 1.0);
    // The same content in another insertion order aligns the same way.
    let a2 = labelled(&[(":a1", "Kamido"), (":a2", "Kamido")], &[], &[]);
    assert_eq!(align(&a2, &b, &AlignOptions::new()).unwrap(), found);
    // Targets tie as well: the smaller target IRI wins.
    let found = align(&b, &a, &AlignOptions::new()).unwrap();
    assert_eq!(
        (found[0].source.as_str(), found[0].target.as_str()),
        (&*id(":b3"), &*id(":a1"))
    );
    assert!(align(&a, &b, &AlignOptions::new().with_threshold(1.5)).is_err());
}

#[test]
fn alignment_uses_synonyms_structure_and_properties() {
    let mut g = Graph::new_multi(true);
    for (c, label) in [
        (":animal", "Animal"),
        (":cat", "House Cat"),
        (":dog", "Dog"),
    ] {
        add(&mut g, c, "rdf:type", "owl:Class");
        add(&mut g, c, "rdfs:label", &format!("\"{label}\""));
    }
    add(&mut g, ":cat", "skos:altLabel", "\"Felis catus\"");
    add(&mut g, ":cat", "rdfs:subClassOf", ":animal");
    add(&mut g, ":dog", "rdfs:subClassOf", ":animal");
    add(&mut g, ":owns", "rdfs:domain", ":animal");
    add(&mut g, ":owns", "rdfs:label", "\"owner of\"");
    let a = g.commit("a");
    let mut g = Graph::new_multi(true);
    for (c, label) in [
        (":Beast", "animal"),
        (":Felis", "felis-catus"),
        (":Hound", "Dogg"),
        (":Rock", "Stone"),
        (":Agate", "Dogs"),
    ] {
        add(&mut g, c, "rdf:type", "owl:Class");
        add(&mut g, c, "skos:prefLabel", &format!("\"{label}\""));
    }
    add(&mut g, ":Felis", "rdfs:subClassOf", ":Beast");
    add(&mut g, ":Hound", "rdfs:subClassOf", ":Beast");
    add(&mut g, ":Agate", "rdfs:subClassOf", ":Rock");
    add(&mut g, ":hasOwner", "rdfs:domain", ":Beast");
    let b = g.commit("b");
    let found = align(&a, &b, &AlignOptions::new()).unwrap();
    let get = |s: &str| {
        found
            .iter()
            .find(|c| c.source == id(s))
            .map(|c| (c.target.clone(), c.matcher.clone(), c.kind))
    };
    assert_eq!(
        get(":animal"),
        Some((id(":Beast"), "label".into(), EntityKind::Class))
    );
    assert_eq!(
        get(":cat"),
        Some((id(":Felis"), "synonym".into(), EntityKind::Class))
    );
    // "Dogg" and "Dogs" are equally close to "Dog": the names alone pick the first IRI, the
    // structure picks the class under the anchored parent.
    assert_eq!(get(":dog").map(|x| x.0), Some(id(":Hound")));
    let plain = align(&a, &b, &AlignOptions::new().with_structural(false)).unwrap();
    let dog_plain = plain
        .iter()
        .find(|c| c.source == id(":dog"))
        .expect("dog is aligned");
    assert_eq!(dog_plain.target, id(":Agate"));
    // Properties are named by their local names when they have no label.
    assert_eq!(get(":owns").map(|x| x.2), Some(EntityKind::Property));
    let lexical = align(&a, &b, &AlignOptions::new().with_structural(false)).unwrap();
    assert!(lexical.iter().all(|c| c.matcher != "structural"));
    let none = align(&a, &b, &AlignOptions::new().with_properties(false)).unwrap();
    assert!(none.iter().all(|c| c.kind == EntityKind::Class));
}

#[test]
fn names_that_are_nodes_count_like_literals() {
    use crate::rdf::{Format, ParseOptions, load_into};
    let load = |g: &mut Graph, doc: &str| {
        let doc = format!(
            "PREFIX a: <http://a/> PREFIX owl: <http://www.w3.org/2002/07/owl#>
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
             PREFIX xl: <http://www.w3.org/2008/05/skos-xl#>
             PREFIX obo: <http://www.geneontology.org/formats/oboInOwl#> {doc}"
        );
        load_into(g, &doc, Format::Turtle, &ParseOptions::default()).unwrap();
    };
    let nodes = [
        "a:1 a owl:Class ; obo:hasRelatedSynonym a:g . a:g rdfs:label \"myocardium\" .",
        "a:2 a owl:Class ; obo:hasExactSynonym [ rdfs:label \"femur\" ] .",
        "a:3 a owl:Class ; xl:prefLabel a:l . a:l a xl:Label ; xl:literalForm \"skull\"@en .",
        "a:4 a owl:Class ; xl:altLabel [ xl:literalForm \"thorax\"@en ] .",
        "a:5 a owl:Class ; xl:hiddenLabel [ xl:literalForm \"kidney\"@en ] .",
        // No names: a node without a text, and the text of another property's node.
        "a:1 obo:hasSynonym a:silent ; obo:hasDefinition [ rdfs:label \"Femur\" ] .",
    ];
    let literals = "a:1 a owl:Class ; obo:hasRelatedSynonym \"myocardium\" .
         a:2 a owl:Class ; obo:hasExactSynonym \"femur\" .
         a:3 a owl:Class ; skos:prefLabel \"skull\"@en .
         a:4 a owl:Class ; skos:altLabel \"thorax\"@en .
         a:5 a owl:Class ; skos:altLabel \"kidney\"@en .";
    let of = |docs: &[&str]| {
        // Each document adds to the ones before, so their order is that of the insertions.
        let mut g = Graph::new_multi(true);
        for n in 1..=docs.len() {
            load(&mut g, &docs[..n].join("\n"));
        }
        g.commit("")
    };
    let reversed: Vec<&str> = nodes.iter().rev().copied().collect();
    let b = labelled(
        &[
            (":1", "Myocardium"),
            (":2", "Femur"),
            (":3", "Skull"),
            (":4", "Thorax"),
            (":5", "Kidney"),
        ],
        &[],
        &[],
    );
    for structural in [true, false] {
        let options = AlignOptions::new().with_structural(structural);
        let expected = align(&of(&[literals]), &b, &options).unwrap();
        let matchers: Vec<&str> = expected.iter().map(|c| c.matcher.as_str()).collect();
        assert_eq!(
            matchers,
            ["synonym", "synonym", "label", "synonym", "synonym"]
        );
        for docs in [&nodes[..], &reversed] {
            assert_eq!(align(&of(docs), &b, &options).unwrap(), expected);
        }
    }
}

#[test]
fn subsumptions_are_proposed_from_label_containment() {
    let a = labelled(
        &[(":viral", "Viral Hepatitis"), (":liver", "Liver")],
        &[],
        &[],
    );
    let b = labelled(&[(":hep", "Hepatitis"), (":liver", "liver")], &[], &[]);
    let found = align(&a, &b, &AlignOptions::new().with_subsumptions(true)).unwrap();
    let sub = found
        .iter()
        .find(|c| c.relation == Relation::Subsumed)
        .expect("a subsumption");
    assert_eq!(
        (
            sub.source.as_str(),
            sub.target.as_str(),
            sub.matcher.as_str()
        ),
        (&*id(":viral"), &*id(":hep"), "containment")
    );
    assert_eq!(
        sub.triple(Vocabulary::Owl).unwrap().1,
        id("rdfs:subClassOf")
    );
    assert_eq!(
        sub.triple(Vocabulary::Skos).unwrap().1,
        id("skos:broadMatch")
    );
    assert!(
        align(&a, &b, &AlignOptions::new())
            .unwrap()
            .iter()
            .all(|c| c.relation == Relation::Equivalent)
    );
}

#[test]
fn generated_pairs_are_reproducible_and_checked() {
    let options = PairOptions::new().with_classes(40);
    let p = generate_pair(7, &options).unwrap();
    let q = generate_pair(7, &options).unwrap();
    assert_eq!(p.a.content_digest(), q.a.content_digest());
    assert_eq!(p.b.content_digest(), q.b.content_digest());
    assert_eq!(p.reference, q.reference);
    let r = generate_pair(8, &options).unwrap();
    assert_ne!(p.b.content_digest(), r.b.content_digest());
    for c in &p.reference {
        assert!(p.a.has_node(&c.source) && p.b.has_node(&c.target), "{c}");
        assert!(c.source.starts_with(NAMESPACE_A) && c.target.starts_with(NAMESPACE_B));
    }
    assert!(generate_pair(1, &PairOptions::new().with_label_noise(1.5)).is_err());
    assert!(generate_pair(1, &PairOptions::new().with_classes(0)).is_err());
    // Both ontologies are RDF that the writer accepts, and coherent on their own.
    for s in [&p.a, &p.b] {
        crate::rdf::serialize(s, crate::rdf::Format::Turtle, &crate::rdf::Prefixes::new()).unwrap();
        assert!(reason(s, Profile::OwlRl).unsatisfiable_classes().is_empty());
    }
}

#[test]
fn alignment_recovers_generated_reference_alignments() {
    let (mut structural, mut lexical) = ((0.0, 0.0), (0.0, 0.0));
    for seed in 0..4 {
        let pair = generate_pair(seed, &PairOptions::new()).unwrap();
        let found = align(&pair.a, &pair.b, &AlignOptions::new()).unwrap();
        let e = evaluate(&found, &pair.reference);
        assert!(e.f1 >= 0.8, "seed {seed}: {e:?}");
        assert_eq!(e.true_positives + e.false_negatives, pair.reference.len());
        structural.0 += e.precision;
        structural.1 += e.recall;
        let lex = align(
            &pair.a,
            &pair.b,
            &AlignOptions::new().with_structural(false),
        )
        .unwrap();
        let e = evaluate(&lex, &pair.reference);
        lexical.0 += e.precision;
        lexical.1 += e.recall;
        let clean = generate_pair(seed, &PairOptions::new().with_label_noise(0.0)).unwrap();
        let e = evaluate(
            &align(&clean.a, &clean.b, &AlignOptions::new()).unwrap(),
            &clean.reference,
        );
        assert!(e.f1 >= 0.97, "seed {seed} without label noise: {e:?}");
    }
    assert!(structural.0 > lexical.0, "{structural:?} {lexical:?}");
    let e = evaluate(&[], &[]);
    assert_eq!((e.precision, e.recall, e.f1), (1.0, 1.0, 1.0));
}

// ---------------------------------------------------------------------------------------------
// Repair.

fn eq(source: &str, target: &str, confidence: f64) -> Correspondence {
    Correspondence::new(
        id(source),
        id(target),
        Relation::Equivalent,
        EntityKind::Class,
        confidence,
        "test",
    )
}

fn classes(names: &[&str], disjoint: &[(&str, &str)], edges: &[(&str, &str)]) -> Snapshot {
    let mut g = Graph::new_multi(true);
    for c in names {
        add(&mut g, c, "rdf:type", "owl:Class");
    }
    for (x, y) in disjoint {
        add(&mut g, x, "owl:disjointWith", y);
    }
    for (x, y) in edges {
        add(&mut g, x, "rdfs:subClassOf", y);
    }
    g.commit("")
}

/// The default graphs of two snapshots as one.
fn union(a: &Snapshot, b: &Snapshot) -> crate::Result<Snapshot> {
    let default = Graphs::default();
    integrate::union((a, &default), (b, &default))
}

/// Whether the union plus the kept correspondences leaves no class unsatisfiable that the
/// union alone leaves satisfiable.
fn coherent(a: &Snapshot, b: &Snapshot, kept: &[Correspondence]) -> bool {
    let mut g = union(a, b).unwrap().branch();
    let before = reason(&g.commit(""), Profile::OwlRl).unsatisfiable_classes();
    for c in kept {
        let (s, p, o) = c.triple(Vocabulary::Owl).unwrap();
        put(&mut g, &s, &p, &o);
    }
    let after = reason(&g.commit(""), Profile::OwlRl).unsatisfiable_classes();
    after.iter().all(|c| before.contains(c))
}

#[test]
fn unions_add_each_new_triple_once_in_linear_time() {
    // `a` has every third triple of `b`, with an annotation that the union keeps.
    let plain = |i: usize| format!("<urn:s{i}> <urn:p> <urn:o{i}> .\n");
    let noted = |i: usize| format!("<urn:s{i}> <urn:p> <urn:o{i}> {{| <urn:by> \"a\" |}} .\n");
    let parse = |doc: String| {
        let options = crate::rdf::ParseOptions::default();
        crate::rdf::parse(&doc, crate::rdf::Format::Turtle, &options, "").unwrap()
    };
    let run = |n: usize| {
        let a = parse((0..n).step_by(3).map(noted).collect());
        let b = parse((0..n).map(plain).collect());
        let both = |i: usize| match i.is_multiple_of(3) {
            true => noted(i),
            false => plain(i),
        };
        let expected = parse((0..n).map(both).collect());
        let start = Instant::now();
        let union = union(&a, &b).unwrap();
        let elapsed = start.elapsed();
        assert_eq!(union.content_digest(), expected.content_digest());
        elapsed
    };
    // Eight times the triples take as long as eight runs, or 8 times as long if every new triple is
    // compared with all before it. Other processes can only slow a run down, so the fastest runs
    // count, and they slow down the eight as much as the one.
    let (mut small, mut large) = (Duration::MAX, Duration::MAX);
    let linear = (0..8).any(|_| {
        small = small.min((0..8).map(|_| run(4_000)).sum());
        large = large.min(run(32_000));
        large * 2 < small * 5
    });
    assert!(
        linear,
        "{small:?} for 8 times 4,000 triples, {large:?} for 32,000"
    );
}

#[test]
fn repair_removes_the_cheapest_conflicting_correspondence() {
    let a = classes(&[":X", ":Y"], &[(":X", ":Y")], &[]);
    let b = classes(&[":Z"], &[], &[]);
    let alignment = [eq(":Y", ":Z", 0.6), eq(":X", ":Z", 0.9)];
    for method in [
        RepairMethod::Auto,
        RepairMethod::Greedy,
        RepairMethod::Exact,
    ] {
        let r = repair(
            &a,
            &b,
            &alignment,
            &RepairOptions::new().with_method(method),
        )
        .unwrap();
        assert_eq!(
            r.removed_correspondences(),
            vec![alignment[0].clone()],
            "{method:?}"
        );
        assert_eq!(r.loss, 600_000);
        assert_eq!(r.unsatisfiable, vec![id(":X"), id(":Y"), id(":Z")]);
        assert!(r.preexisting.is_empty());
        assert_eq!(r.optimal, method != RepairMethod::Greedy, "{method:?}");
        // Every removal is explained by a conflict whose derivation rests on its triple.
        for removal in &r.removed {
            assert!(!removal.conflicts.is_empty());
            for &k in &removal.conflicts {
                let conflict = &r.conflicts[k];
                assert!(conflict.correspondences.contains(&removal.index));
                assert_eq!(conflict.explanation[0].relation, "unsat");
                let (s, p, o) = r.alignment[removal.index].triple(Vocabulary::Owl).unwrap();
                assert!(
                    conflict
                        .explanation
                        .iter()
                        .any(|st| st.kind == ExplanationKind::Asserted
                            && st.fact == [s.clone(), p.clone(), o.clone()])
                );
            }
        }
        assert!(coherent(&a, &b, &r.kept_correspondences()));
    }
}

#[test]
fn exact_repair_beats_greedy_when_confidences_mislead() {
    // X1 is disjoint with X2 and X3: X1 ≡ Z conflicts with both other correspondences, which
    // agree with each other. Greedy keeps the most confident one and loses 1.0; the minimum
    // loses 0.9.
    let a = classes(
        &[":X1", ":X2", ":X3"],
        &[(":X1", ":X2"), (":X1", ":X3")],
        &[],
    );
    let b = classes(&[":Z"], &[], &[]);
    let alignment = [
        eq(":X1", ":Z", 0.9),
        eq(":X2", ":Z", 0.5),
        eq(":X3", ":Z", 0.5),
    ];
    let exact = repair(&a, &b, &alignment, &RepairOptions::new()).unwrap();
    assert_eq!(exact.method, RepairMethod::Exact);
    assert!(exact.optimal);
    assert_eq!(exact.removed_correspondences(), vec![alignment[0].clone()]);
    assert_eq!(exact.loss, 900_000);
    assert_eq!(exact.conflicts.len(), 2);
    let greedy = repair(
        &a,
        &b,
        &alignment,
        &RepairOptions::new().with_method(RepairMethod::Greedy),
    )
    .unwrap();
    assert_eq!(greedy.loss, 1_000_000);
    assert!(!greedy.optimal);
    for r in [&exact, &greedy] {
        assert!(coherent(&a, &b, &r.kept_correspondences()));
    }
    // Out of reach: an error for Exact, the greedy repair with the reason for Auto.
    let small = RepairOptions::new().with_exact_limit(1);
    assert!(matches!(
        repair(&a, &b, &alignment, &small.with_method(RepairMethod::Exact)),
        Err(crate::Error::LimitExceeded(_))
    ));
    let auto = repair(&a, &b, &alignment, &small).unwrap();
    assert_eq!(auto.method, RepairMethod::Greedy);
    assert!(auto.reason.as_deref().unwrap().contains("exact_limit"));
}

#[test]
fn a_limit_of_updates_ends_the_exact_search() {
    // Twelve classes that all exclude each other, each equivalent to Z: every class has a conflict
    // to minimize, again after each hitting set.
    let names: Vec<String> = (0..12).map(|i| format!(":X{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut disjoint = Vec::new();
    for (i, x) in names.iter().enumerate() {
        disjoint.extend(names[..i].iter().map(|y| (*x, *y)));
    }
    let a = classes(&names, &disjoint, &[]);
    let b = classes(&[":Z"], &[], &[]);
    let alignment: Vec<Correspondence> = names.iter().map(|x| eq(x, ":Z", 0.5)).collect();
    let run = |options: RepairOptions| repair(&a, &b, &alignment, &options);
    let unlimited = RepairOptions::new().with_max_updates(u64::MAX);
    let full = run(unlimited).unwrap();
    let greedy = run(unlimited.with_method(RepairMethod::Greedy)).unwrap();
    assert_eq!((full.method, full.kept.len()), (RepairMethod::Exact, 1));
    assert_eq!((full.updates, greedy.updates), (276, 46));
    // The limit is exact, and what comes after it is the greedy repair.
    assert_eq!(
        run(unlimited.with_max_updates(full.updates)).unwrap(),
        full,
        "{} updates",
        full.updates
    );
    for limit in [0, 1, 20, full.updates - 1] {
        let options = unlimited.with_max_updates(limit);
        let reason = format!("the exact search exceeded max_updates ({limit})");
        // The first update finds the unsatisfiable classes, for both methods.
        let expected = Repair {
            reason: Some(reason.clone()),
            updates: limit.max(1) + greedy.updates - 1,
            ..greedy.clone()
        };
        assert_eq!(run(options).unwrap(), expected);
        assert!(matches!(
            run(options.with_method(RepairMethod::Exact)),
            Err(crate::Error::LimitExceeded(message)) if message == reason
        ));
        assert_eq!(
            run(options.with_method(RepairMethod::Greedy)).unwrap(),
            greedy
        );
    }
    // A reasoning past its own limits is an error, not a reason for the greedy repair.
    for options in [unlimited.with_max_facts(10), unlimited.with_max_work(10)] {
        assert!(matches!(run(options), Err(crate::Error::LimitExceeded(_))));
    }
}

#[test]
fn greedy_conflicts_are_minimal() {
    // C is below A0, A1 and A2. Two of them are disjoint, but the derivation that is found first
    // is that of the empty intersection of all three.
    let a = snapshot(
        &[
            (":A2", "owl:disjointWith", ":A0"),
            (":Bad", "owl:intersectionOf", "_:l"),
            (":Bad", "rdfs:subClassOf", "owl:Nothing"),
        ],
        &[("_:l", &[":A0", ":A1", ":A2"])],
    );
    let b = classes(&[], &[], &[(":C", ":B0"), (":C", ":B1"), (":C", ":B2")]);
    let alignment = [
        eq(":A0", ":B0", 0.9),
        eq(":A1", ":B1", 0.8),
        eq(":A2", ":B2", 0.7),
    ];
    let unsatisfiable = |set: &[usize], class: &str| {
        let mut g = union(&a, &b).unwrap().branch();
        for &i in set {
            let (s, p, o) = alignment[i].triple(Vocabulary::Owl).unwrap();
            put(&mut g, &s, &p, &o);
        }
        reason(&g.commit(""), Profile::OwlRl).is_unsatisfiable(class)
    };
    let greedy = RepairOptions::new().with_method(RepairMethod::Greedy);
    for options in [greedy, RepairOptions::new().with_exact_limit(1)] {
        let r = repair(&a, &b, &alignment, &options).unwrap();
        assert_eq!(r.method, RepairMethod::Greedy);
        assert_eq!(r.removed_correspondences(), vec![alignment[2].clone()]);
        assert_eq!(r.removed[0].conflicts, vec![0]);
        let [conflict] = &r.conflicts[..] else {
            panic!("{:?}", r.conflicts)
        };
        let set = &conflict.correspondences;
        assert_eq!(set, &vec![0, 2]);
        assert!(unsatisfiable(set, &conflict.class));
        for i in set {
            let fewer: Vec<usize> = set.iter().copied().filter(|x| x != i).collect();
            assert!(!unsatisfiable(&fewer, &conflict.class), "without {i}");
        }
        let (s, p, o) = alignment[1].triple(Vocabulary::Owl).unwrap();
        let unrelated = [s, p, o];
        assert!(conflict.explanation.iter().all(|x| x.fact != unrelated));
    }
}

#[test]
fn preexisting_unsatisfiability_is_left_alone() {
    let a = classes(
        &[":X", ":Y", ":Bad"],
        &[(":X", ":Y")],
        &[(":Bad", ":X"), (":Bad", ":Y")],
    );
    let b = classes(&[":Q"], &[], &[]);
    let alignment = [eq(":Bad", ":Q", 0.5), eq(":X", ":Q", 0.4)];
    let r = repair(&a, &b, &alignment, &RepairOptions::new()).unwrap();
    assert_eq!(r.preexisting, vec![id(":Bad")]);
    // Q ≡ Bad makes Q unsatisfiable; X ≡ Q alone is harmless.
    assert_eq!(r.removed_correspondences(), vec![alignment[0].clone()]);
    assert!(coherent(&a, &b, &r.kept_correspondences()));
    // Bad requests are refused.
    assert!(repair(&a, &b, &[eq(":X", ":Q", 1.5)], &RepairOptions::new()).is_err());
    assert!(
        repair(
            &a,
            &b,
            &[eq(":X", ":Q", 0.5), eq(":X", ":Q", 0.7)],
            &RepairOptions::new()
        )
        .is_err()
    );
    let none = repair(&a, &b, &[], &RepairOptions::new()).unwrap();
    assert!(none.removed.is_empty() && none.optimal);
}

/// The minimum-weight repair by enumeration: smallest weight, fewest correspondences, then
/// the smallest sorted index list.
fn brute_force(a: &Snapshot, b: &Snapshot, alignment: &[Correspondence]) -> (u64, Vec<usize>) {
    let mut best: Option<(u64, usize, Vec<usize>)> = None;
    for mask in 0u32..(1 << alignment.len()) {
        let removed: Vec<usize> = (0..alignment.len())
            .filter(|i| mask & (1 << i) != 0)
            .collect();
        let weight: u64 = removed.iter().map(|&i| alignment[i].weight()).sum();
        if best
            .as_ref()
            .is_some_and(|b| (weight, removed.len(), &removed) >= (b.0, b.1, &b.2))
        {
            continue;
        }
        let kept: Vec<Correspondence> = (0..alignment.len())
            .filter(|i| mask & (1 << i) == 0)
            .map(|i| alignment[i].clone())
            .collect();
        if coherent(a, b, &kept) {
            best = Some((weight, removed.len(), removed));
        }
    }
    let b = best.expect("removing everything is a repair");
    (b.0, b.2)
}

#[test]
fn exact_repairs_are_minimal_against_brute_force() {
    let mut conflicted = 0;
    for seed in 0..8 / ONE_IN as u64 {
        let mut rng = Rng::new(seed);
        let names_a: Vec<String> = (0..5).map(|i| format!(":a{i}")).collect();
        let names_b: Vec<String> = (0..4).map(|i| format!(":b{i}")).collect();
        let pick = |rng: &mut Rng, v: &[String]| v[rng.below(v.len() as u64) as usize].clone();
        let mut ga = Graph::new_multi(true);
        let mut gb = Graph::new_multi(true);
        for (g, names) in [(&mut ga, &names_a), (&mut gb, &names_b)] {
            for (k, n) in names.iter().enumerate() {
                put(g, &id(n), &id("rdf:type"), &id("owl:Class"));
                if k > 0 {
                    let parent = names[rng.below(k as u64) as usize].clone();
                    put(g, &id(n), &id("rdfs:subClassOf"), &id(&parent));
                }
            }
            for _ in 0..2 {
                let (x, y) = (pick(&mut rng, names), pick(&mut rng, names));
                if x != y {
                    put(g, &id(&x), &id("owl:disjointWith"), &id(&y));
                }
            }
        }
        let (a, b) = (ga.commit("a"), gb.commit("b"));
        let mut alignment: Vec<Correspondence> = Vec::new();
        while alignment.len() < 7 {
            let (x, y) = (pick(&mut rng, &names_a), pick(&mut rng, &names_b));
            let confidence = (1 + rng.below(9)) as f64 / 10.0;
            let relation = match rng.below(4) {
                0 => Relation::Subsumed,
                1 => Relation::Subsumes,
                _ => Relation::Equivalent,
            };
            let c = Correspondence::new(
                id(&x),
                id(&y),
                relation,
                EntityKind::Class,
                confidence,
                "random",
            );
            if alignment
                .iter()
                .all(|d| d.triple(Vocabulary::Owl).unwrap() != c.triple(Vocabulary::Owl).unwrap())
            {
                alignment.push(c);
            }
        }
        let r = repair(&a, &b, &alignment, &RepairOptions::new()).unwrap();
        assert!(r.optimal && r.method == RepairMethod::Exact);
        assert!(coherent(&a, &b, &r.kept_correspondences()), "seed {seed}");
        let (weight, removed) = brute_force(&a, &b, &r.alignment);
        assert_eq!(r.loss, weight, "seed {seed}");
        let got: Vec<usize> = r.removed.iter().map(|x| x.index).collect();
        assert_eq!(got, removed, "seed {seed}");
        conflicted += usize::from(!r.removed.is_empty());
        // The greedy repair is coherent and maximal: putting back any removed correspondence
        // breaks coherence.
        let g = repair(
            &a,
            &b,
            &alignment,
            &RepairOptions::new().with_method(RepairMethod::Greedy),
        )
        .unwrap();
        let kept = g.kept_correspondences();
        assert!(coherent(&a, &b, &kept), "seed {seed}");
        assert!(g.loss >= r.loss);
        for removal in &g.removed {
            let mut more = kept.clone();
            more.push(g.alignment[removal.index].clone());
            assert!(
                !coherent(&a, &b, &more),
                "seed {seed}: greedy dropped a harmless correspondence"
            );
        }
    }
    assert!(conflicted > 2 / ONE_IN, "{conflicted}");
    // Overlapping conflicts: {P1, P2} and {P2, P3} share P2 ≡ Z1, {Q1, Q2} and {Q1, Q3} share
    // Q1 ≡ Z2. The search meets a heavier repair first ({P1, P2, Q1}: 0.35), and the lightest
    // one ({P2, Q1}: 0.3) only stays within reach if the bound counts a shared correspondence
    // once.
    let a = classes(
        &[":P1", ":P2", ":P3", ":Q1", ":Q2", ":Q3"],
        &[
            (":P1", ":P2"),
            (":P2", ":P3"),
            (":Q1", ":Q2"),
            (":Q1", ":Q3"),
        ],
        &[],
    );
    let b = classes(&[":Z1", ":Z2"], &[], &[]);
    let alignment = [
        eq(":P1", ":Z1", 0.05),
        eq(":P2", ":Z1", 0.2),
        eq(":P3", ":Z1", 0.25),
        eq(":Q1", ":Z2", 0.1),
        eq(":Q2", ":Z2", 0.3),
        eq(":Q3", ":Z2", 0.3),
    ];
    let r = repair(&a, &b, &alignment, &RepairOptions::new()).unwrap();
    assert_eq!(r.conflicts.len(), 4);
    assert_eq!(r.loss, 300_000);
    assert_eq!(
        r.removed_correspondences(),
        vec![alignment[1].clone(), alignment[3].clone()]
    );
    assert_eq!(brute_force(&a, &b, &r.alignment), (300_000, vec![1, 3]));
}

// ---------------------------------------------------------------------------------------------
// Integration.

#[test]
fn taxonomy_keeps_both_paths_to_a_shared_ancestor() {
    let direct = [(":Z", ":B"), (":Z", ":C"), (":B", ":A"), (":C", ":A")];
    let a = classes(&[], &[], &direct);
    let b = classes(&[], &[], &[(":Y", ":X")]);
    let alignment = [eq(":A", ":Y", 1.0)];
    let out = integrate(&a, &b, &alignment, &IntegrateOptions::new()).unwrap();
    for (x, y) in direct.into_iter().chain([(":A", ":X")]) {
        assert!(out.taxonomy.has_edge(&id(x), &id(y)));
    }
    assert_eq!(out.taxonomy.edge_count(), 5);
    let r = out.report;
    assert_eq!(
        (r.classes, r.groups, r.merged_groups, r.taxonomy_edges),
        (6, 5, 1, 5)
    );
    // Z, B and C are below Y; all four classes of a are below X.
    assert_eq!(r.cross_subsumptions, 7);
}

#[test]
fn integration_records_provenance_and_builds_a_taxonomy() {
    let a = labelled(
        &[(":a/Animal", "Animal"), (":a/Cat", "Cat")],
        &[(":a/Cat", ":a/Animal")],
        &[],
    );
    let b = labelled(
        &[
            (":b/Beast", "Animal"),
            (":b/Dog", "Dog"),
            (":b/Kitty", "Cat"),
        ],
        &[(":b/Dog", ":b/Beast"), (":b/Kitty", ":b/Beast")],
        &[],
    );
    let found = align(&a, &b, &AlignOptions::new()).unwrap();
    assert_eq!(found.len(), 2);
    let out = integrate(&a, &b, &found, &IntegrateOptions::new()).unwrap();
    assert_eq!(out.snapshot.parent_id(), Some(a.version_id()));
    let view = crate::rdf::RdfView::new(&out.snapshot).unwrap();
    let attrs = view
        .annotations(
            &id(":a/Animal"),
            &id("owl:equivalentClass"),
            &id(":b/Beast"),
            None,
        )
        .expect("the correspondence's triple");
    assert_eq!(attrs.get("confidence"), Some(&Value::Float(1.0)));
    assert_eq!(attrs.get("matcher"), Some(&Value::Str("label".into())));
    assert_eq!(
        attrs.get("provenance"),
        Some(&Value::Str("chronograph.ontology".into()))
    );
    // Every triple of b is there, with its IRIs (and namespaces) unchanged.
    for q in crate::rdf::RdfView::new(&b).unwrap().quads() {
        assert!(view.contains(q.subject(), q.predicate(), q.object(), None));
    }
    let ttl = crate::rdf::serialize(
        &out.snapshot,
        crate::rdf::Format::Turtle,
        &crate::rdf::Prefixes::new(),
    )
    .unwrap();
    assert!(
        ttl.contains("attr:confidence 1.0E0") && ttl.contains("attr:matcher \"label\""),
        "{ttl}"
    );
    // The taxonomy: three groups, Cat and Dog under Animal.
    let t = &out.taxonomy;
    assert_eq!(t.node_count(), 3);
    let animal = id(":a/Animal");
    let cat = id(":a/Cat");
    assert!(t.has_edge(&cat, &animal) && t.has_edge(&id(":b/Dog"), &animal));
    assert_eq!(t.edge_count(), 2);
    assert_eq!(
        t.node_attr(&cat, "members").unwrap(),
        Some(Value::List(
            vec![
                Value::Str(cat.as_str().into()),
                Value::Str(id(":b/Kitty").into())
            ]
            .into()
        ))
    );
    let r = &out.report;
    assert_eq!(
        (
            r.correspondences,
            r.written,
            r.removed,
            r.groups,
            r.merged_groups
        ),
        (2, 2, 0, 3, 2)
    );
    assert!(r.cross_subsumptions >= 2 && r.unsatisfiable.is_empty());
    // With the SKOS vocabulary the classes stay apart.
    let skos = integrate(
        &a,
        &b,
        &found,
        &IntegrateOptions::new().with_vocabulary(Vocabulary::Skos),
    )
    .unwrap();
    assert_eq!(skos.report.groups, 5);
    assert!(crate::rdf::RdfView::new(&skos.snapshot).unwrap().contains(
        &id(":a/Cat"),
        &id("skos:exactMatch"),
        &id(":b/Kitty"),
        None
    ));
}

#[test]
fn what_is_written_keeps_the_smallest_weight_of_a_pair() {
    let none = Vec::<(&str, Value)>::new;
    let (a, b) = (id(":a"), id(":b"));
    let between = |s: &Snapshot| s.parallel_edges_between(&a, &b).unwrap();
    // `before` with one triple more, of weight 1, between the nodes `a` and `b`.
    let check = |before: &Snapshot, after: &Snapshot, key: &str| {
        let (old, mut new) = (between(before), between(after));
        let least = new.iter().map(|e| e.weight).min();
        assert_eq!(after.weight(&a, &b).ok(), least);
        let added = new.iter().position(|e| &*e.key == key).unwrap();
        assert_eq!(new.remove(added).weight, 1);
        assert_eq!(new, old);
        let read = Snapshot::from_bytes(&after.to_bytes()).unwrap();
        assert_eq!(read.content_digest(), after.content_digest());
    };
    let (p, q) = (id(":p"), id(":q"));
    let other = snapshot(&[(":a", ":q", ":b")], &[]);
    for least in [0, 1, 5] {
        // The triple that the new one follows from, and an edge of a graph that nobody reads.
        for triple in [least, 1] {
            let mut g = Graph::new_multi(true);
            add(&mut g, ":p", "rdfs:subPropertyOf", ":q");
            add(&mut g, ":a", ":p", ":b");
            g.set_parallel_edge(&a, &b, &p, triple, none()).unwrap();
            let route = Some("urn:route urn:costs");
            g.add_parallel_edge(&a, &b, route, least, none()).unwrap();
            let s = g.commit("");
            let r = reason(&s, Profile::Rdfs);
            check(&s, &r.materialize("").unwrap(), &q);
            for graph in ["urn:costs", "urn:new"] {
                let m = r.materialize_into(Some(graph), "").unwrap();
                check(&s, &m, &edge_key(&q, Some(graph)));
            }
            let out = integrate(&s, &other, &[], &IntegrateOptions::new()).unwrap();
            check(&s, &out.snapshot, &q);
        }
    }
}

/// Unions and intersections, a list in an anonymous class, and lists that name no class.
fn set_axioms(ns: &str) -> Snapshot {
    let doc = format!(
        "PREFIX owl: <http://www.w3.org/2002/07/owl#>
         PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
         PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         PREFIX : <{EX}{ns}/>
         :Animal owl:unionOf ( :Cat :Dog ) .
         :Pet owl:intersectionOf ( :Animal :Tame ) .
         :Bird rdfs:subClassOf [ owl:unionOf ( :Flying [ owl:intersectionOf ( :Running :Big ) ] ) ] .
         :Season owl:oneOf ( :Winter :Summer ) .
         [] a owl:AllDifferent ; owl:distinctMembers ( :Ann :Bob ) .
         [] a owl:AllDisjointClasses ; owl:members ( :Fish :Fowl ) .
         :uncle owl:propertyChainAxiom ( :parent :brother ) .
         :Empty owl:unionOf () .
         :Open owl:unionOf [ rdf:first :Lost ] .
         :Loop owl:intersectionOf _:l . _:l rdf:first :Round ; rdf:rest _:l .
         :Mixed owl:unionOf ( owl:Thing \"text\" ) ."
    );
    let options = crate::rdf::ParseOptions::default();
    crate::rdf::parse(&doc, crate::rdf::Format::Turtle, &options, "").unwrap()
}

#[test]
fn union_and_intersection_axioms_name_classes() {
    let (a, b) = (set_axioms("a"), set_axioms("b"));
    let named = [
        "Animal", "Big", "Bird", "Cat", "Dog", "Flying", "Mixed", "Pet", "Running", "Tame",
    ];
    let of =
        |ns: &str| -> Vec<String> { named.iter().map(|c| id(&format!(":{ns}/{c}"))).collect() };
    // The reasoner finds the same classes, owl:Thing and owl:Nothing aside.
    let mut classes = reason(&a, Profile::OwlRl).classes();
    classes.retain(|c| !c.starts_with(OWL));
    assert_eq!(classes, of("a"));
    let found = align(&a, &b, &AlignOptions::new()).unwrap();
    let pairs: Vec<_> = found
        .iter()
        .map(|c| (c.source.clone(), c.target.clone(), c.confidence))
        .collect();
    let expected = of("a").into_iter().zip(of("b")).map(|(x, y)| (x, y, 1.0));
    assert_eq!(pairs, expected.collect::<Vec<_>>());
    // Every class counts for the ontology it comes from, and every merged group for both.
    let sources = |i: &Integration| -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for n in i.taxonomy.nodes() {
            let sides = i.taxonomy.node_attr(&n, "ontologies").unwrap().unwrap();
            *out.entry(format!("{sides:?}")).or_default() += 1;
        }
        out
    };
    let apart = integrate(&a, &b, &[], &IntegrateOptions::new()).unwrap();
    assert_eq!(apart.report.classes, 20);
    assert_eq!(
        sources(&apart).into_values().collect::<Vec<_>>(),
        vec![10, 10]
    );
    let merged = integrate(&a, &b, &found, &IntegrateOptions::new()).unwrap();
    assert_eq!(
        (merged.report.groups, merged.report.merged_groups),
        (10, 10)
    );
    assert_eq!(sources(&merged).into_values().collect::<Vec<_>>(), vec![10]);
}

#[test]
fn classes_that_only_the_reasoner_finds_have_a_source() {
    // A property under rdfs:subClassOf makes classes of the terms it relates.
    let a = snapshot(
        &[
            (":isA", "rdfs:subPropertyOf", "rdfs:subClassOf"),
            (":Cat", ":isA", ":Animal"),
        ],
        &[],
    );
    let b = classes(&[":Beast"], &[], &[]);
    let mut under = eq(":Animal", ":Beast", 1.0);
    under.relation = Relation::Subsumed;
    let out = integrate(&a, &b, &[under], &IntegrateOptions::new()).unwrap();
    let side = |c: &str| {
        let list = out.taxonomy.node_attr(&id(c), "ontologies").unwrap();
        format!("{:?}", list.unwrap())
    };
    let one = |x: &str| format!("{:?}", Value::List(vec![Value::Str(x.into())].into()));
    assert_eq!(side(":Cat"), one("a"));
    assert_eq!(side(":Animal"), one("a"));
    assert_eq!(side(":Beast"), one("b"));
    // Cat and Animal are below Beast.
    assert_eq!(out.report.cross_subsumptions, 2);
}

#[test]
fn every_class_of_a_taxonomy_has_a_source() {
    // rdfs8 and rdfs13 put classes below rdfs:Resource and datatypes below rdfs:Literal. All
    // properties are classes here, also `:likes`, which `b` has as a predicate only.
    let a = snapshot(
        &[
            (":Cat", "rdf:type", "rdfs:Class"),
            (":Code", "rdf:type", "rdfs:Datatype"),
        ],
        &[],
    );
    let b = snapshot(
        &[
            (":Dog", "rdf:type", "rdfs:Class"),
            ("rdf:Property", "rdfs:subClassOf", "rdfs:Class"),
            (":rex", ":likes", ":tom"),
        ],
        &[],
    );
    // No ontology mentions `:Animal` and `:Pet`.
    let (mut under, mut over) = (eq(":Cat", ":Animal", 0.9), eq(":Pet", ":Dog", 0.9));
    (under.relation, over.relation) = (Relation::Subsumed, Relation::Subsumes);
    let alignment = [under, over];
    let side = |x: &str| Value::List(vec![Value::Str(x.into())].into());
    let both = [
        (":Animal", "b"),
        (":Cat", "a"),
        (":Dog", "b"),
        (":Pet", "a"),
    ];
    let rdfs = [(":Code", "a"), (":likes", "b")];
    for (profile, more) in [(Profile::OwlRl, &[][..]), (Profile::Rdfs, &rdfs[..])] {
        let options = RepairOptions::new().with_profile(profile);
        let options = IntegrateOptions::new().with_repair_options(options);
        let out = integrate(&a, &b, &alignment, &options).unwrap();
        let sources: BTreeMap<String, Value> = out
            .taxonomy
            .nodes()
            .iter()
            .map(|n| {
                let sides = out.taxonomy.node_attr(n, "ontologies").unwrap();
                (n.to_string(), sides.unwrap())
            })
            .collect();
        let expected = both.iter().chain(more).map(|(c, x)| (id(c), side(x)));
        assert_eq!(sources, expected.collect(), "{profile:?}");
        assert_eq!(out.report.classes, sources.len());
        // Cat is below Animal, and Dog below Pet.
        assert_eq!(out.report.cross_subsumptions, 2);
    }
}

#[test]
fn correspondences_that_share_a_triple_keep_their_evidence() {
    // The same IRIs are a class and a property, so a pair has two correspondences, which are one
    // SKOS triple but two OWL axioms.
    let punned = |c: &str| snapshot(&[(c, "rdf:type", "owl:Class"), (c, "rdfs:domain", c)], &[]);
    let (a, b) = (punned(":X"), punned(":Y"));
    let class = eq(":X", ":Y", 0.9);
    for relation in [Relation::Equivalent, Relation::Subsumed, Relation::Subsumes] {
        for (confidence, matcher) in [(0.9, "test"), (0.8, "test"), (0.9, "other")] {
            let mut class = class.clone();
            class.relation = relation;
            let mut property = class.clone();
            property.kind = EntityKind::Property;
            (property.confidence, property.matcher) = (confidence, matcher.into());
            let given = [class.clone(), property.clone()];
            for vocabulary in [Vocabulary::Owl, Vocabulary::Skos] {
                let options = IntegrateOptions::new().with_vocabulary(vocabulary);
                let out = integrate(&a, &b, &given, &options);
                let same = (class.confidence, &class.matcher) == (confidence, &property.matcher);
                if vocabulary == Vocabulary::Skos && !same {
                    let e = out.unwrap_err().to_string();
                    let both = format!("({class} and {property})");
                    assert!(e.contains("different evidence") && e.contains(&both), "{e}");
                    continue;
                }
                // Every correspondence finds its evidence on its triple, and the report counts
                // the triples.
                let out = out.unwrap();
                let view = crate::rdf::RdfView::new(&out.snapshot).unwrap();
                for c in &given {
                    let (s, p, o) = c.triple(vocabulary).unwrap();
                    let attrs = view.annotations(&s, &p, &o, None).expect("written");
                    assert_eq!(attrs.get("confidence"), Some(&Value::Float(c.confidence)));
                    assert_eq!(
                        attrs.get("matcher"),
                        Some(&Value::Str(c.matcher.as_str().into()))
                    );
                }
                let annotated = view
                    .quads()
                    .iter()
                    .filter(|q| !q.annotations().is_empty())
                    .count();
                assert_eq!(out.report.written, annotated);
                assert_eq!(annotated, if vocabulary == Vocabulary::Owl { 2 } else { 1 });
                // What an ontology asserts already is not written, whatever its evidence.
                let mut other = property.clone();
                other.confidence = 0.1;
                let again = [class.clone(), other];
                let again = integrate(&out.snapshot, &b, &again, &options).unwrap();
                assert_eq!(
                    (again.report.written, again.report.already_asserted),
                    (0, 2)
                );
            }
        }
    }
}

#[test]
fn a_repair_decides_which_correspondences_share_a_triple() {
    // X is a class below B, which is disjoint from A, and a property as well.
    let a = snapshot(
        &[
            (":A", "rdf:type", "owl:Class"),
            (":A", "rdf:type", "owl:ObjectProperty"),
            (":A", "owl:disjointWith", ":B"),
        ],
        &[],
    );
    let b = snapshot(
        &[
            (":X", "rdfs:subClassOf", ":B"),
            (":X", "rdf:type", "owl:ObjectProperty"),
        ],
        &[],
    );
    let mut property = eq(":A", ":X", 0.9);
    property.kind = EntityKind::Property;
    let given = [eq(":A", ":X", 0.5), property.clone()];
    let skos = IntegrateOptions::new().with_vocabulary(Vocabulary::Skos);
    let out = integrate(&a, &b, &given, &skos).unwrap();
    assert_eq!(out.correspondences, std::slice::from_ref(&property));
    assert_eq!((out.report.removed, out.report.written), (1, 1));
    let e = integrate(&a, &b, &given, &skos.with_repair(false)).unwrap_err();
    assert!(e.to_string().contains("different evidence"), "{e}");
}

#[test]
fn correspondences_relate_absolute_iris() {
    use crate::Error;
    let (a, b) = (classes(&[":A"], &[], &[]), classes(&[":B"], &[], &[]));
    let term = "<<( urn:a urn:p urn:b )>>";
    let versions = a.inner.lineage.sequence();
    for end in [
        "", "relative", "urn:A<", "urn:A B", "urn:A\n", "1:b", "_:b", "\"x\"", term,
    ] {
        for (source, target) in [(end, "urn:B"), ("urn:A", end)] {
            let (relation, kind) = (Relation::Subsumes, EntityKind::Class);
            let c = Correspondence::new(source, target, relation, kind, 1.0, "test");
            let given = std::slice::from_ref(&c);
            let mut refused = vec![super::repair(&a, &b, given, &RepairOptions::new()).err()];
            for vocabulary in [Vocabulary::Owl, Vocabulary::Skos] {
                refused.push(c.triple(vocabulary).err());
                for repair in [true, false] {
                    let options = IntegrateOptions::new().with_vocabulary(vocabulary);
                    let out = integrate(&a, &b, given, &options.with_repair(repair));
                    refused.push(out.err());
                }
            }
            let why = format!("a correspondence relates two absolute IRIs, not {end:?}");
            for e in refused {
                assert_eq!(e, Some(Error::InvalidArgument(why.clone())), "{c}");
            }
        }
    }
    assert_eq!(
        a.inner.lineage.sequence(),
        versions,
        "nothing was committed"
    );
    // One that no ontology knows can be written.
    let unknown = [eq(":Unknown", ":B", 1.0)];
    let out = integrate(&a, &b, &unknown, &IntegrateOptions::new()).unwrap();
    let turtle = crate::rdf::serialize(
        &out.snapshot,
        crate::rdf::Format::Turtle,
        &Default::default(),
    );
    assert!(turtle.unwrap().contains("Unknown"));
}

#[test]
fn an_edge_of_an_ontology_that_is_no_triple_is_an_error_where_it_is_read() {
    use crate::Error;
    let given = [eq(":A", ":B", 1.0)];
    let good = [classes(&[":A"], &[], &[]), classes(&[":B"], &[], &[])];
    for (s, p, o) in [
        ("urn:a", "knows", "urn:b"),
        ("\"x\"", "urn:p", "urn:b"),
        ("urn:a", "urn:p", "b"),
    ] {
        for side in 0..2 {
            for graph in [None, Some("urn:g")] {
                let mut both = good.clone();
                let mut g = both[side].branch();
                put(&mut g, s, &edge_key(p, graph), o);
                both[side] = g.commit("");
                let [a, b] = &both;
                let versions = a.inner.lineage.sequence();
                let mut refused = vec![
                    align(a, b, &AlignOptions::new()).err(),
                    super::repair(a, b, &given, &RepairOptions::new()).err(),
                ];
                for repair in [true, false] {
                    let options = IntegrateOptions::new().with_repair(repair);
                    refused.push(integrate(a, b, &given, &options).err());
                }
                // They read the default graphs; an integration also writes the others of `b`.
                let read = [graph.is_none(), graph.is_none(), side == 1, side == 1];
                let read = read.map(|also| also || graph.is_none());
                for (e, read) in refused.iter().zip(read) {
                    let what = format!("{s} {p} {o} of ontology {side} in {graph:?}: {e:?}");
                    assert_eq!(matches!(e, Some(Error::InvalidArgument(_))), read, "{what}");
                    assert!(read || e.is_none(), "{what}");
                }
                if graph.is_none() {
                    assert_eq!(
                        a.inner.lineage.sequence(),
                        versions,
                        "nothing was committed"
                    );
                }
            }
        }
    }
}

#[test]
fn integration_reasons_within_the_limits_of_its_options() {
    let a = classes(&[":A", ":B"], &[], &[(":A", ":B")]);
    let b = classes(&[":Z"], &[], &[]);
    let limits = |o: RepairOptions| {
        let options = IntegrateOptions::new()
            .with_repair_options(o)
            .with_repair(false);
        integrate(&a, &b, &[eq(":A", ":Z", 1.0)], &options)
    };
    assert!(limits(RepairOptions::new()).is_ok());
    for tight in [
        RepairOptions::new().with_max_facts(10),
        RepairOptions::new().with_max_work(10),
    ] {
        assert!(matches!(limits(tight), Err(crate::Error::LimitExceeded(_))));
    }
}

#[test]
fn a_lineage_keeps_only_the_ids_of_the_ontologies_integrated_into_it() {
    let a = classes(&[":A", ":B"], &[], &[(":A", ":B")]);
    let b = classes(&[":Y", ":Z"], &[(":Y", ":Z")], &[]);
    let alignment = [eq(":A", ":Z", 1.0), eq(":B", ":Y", 0.5)];
    let symbols = &a.inner.lineage.symbols;
    let own = symbols.len();
    // A repair only reads the ontologies, whether it succeeds or not, and an integration that
    // exceeds the limits of reasoning takes the new IDs back.
    let out = repair(&a, &b, &alignment, &RepairOptions::new()).unwrap();
    assert_eq!((out.removed.len(), symbols.len()), (1, own));
    let tight = RepairOptions::new().with_max_work(10);
    assert!(repair(&a, &b, &alignment, &tight).is_err());
    for repaired in [true, false] {
        let options = IntegrateOptions::new()
            .with_repair_options(tight)
            .with_repair(repaired);
        assert!(integrate(&a, &b, &alignment, &options).is_err());
        assert_eq!(symbols.len(), own);
    }
    let out = integrate(&a, &b, &alignment, &IntegrateOptions::new()).unwrap();
    assert_eq!(symbols.len(), out.snapshot.node_count());
    assert!(symbols.len() > own);
}

fn blank_nodes(s: &Snapshot) -> usize {
    crate::rdf::to_dataset(s).unwrap().blank_node_count()
}

#[test]
fn blank_nodes_of_two_ontologies_stay_apart() {
    let turtle = |doc: &str| {
        let doc = format!("PREFIX : <{EX}> PREFIX owl: <{OWL}> {doc}");
        let options = crate::rdf::ParseOptions::default();
        crate::rdf::parse(&doc, crate::rdf::Format::Turtle, &options, "").unwrap()
    };
    // Two documents about somebody: two persons.
    let a = turtle("[ a :Person ] . :Cat a owl:Class .");
    let b = turtle("[ a :Person ] . :Dog a owl:Class .");
    let out = integrate(&a, &b, &[], &IntegrateOptions::new()).unwrap();
    assert_eq!((out.report.triples, blank_nodes(&out.snapshot)), (4, 2));
    // The same label for a cat and a dog.
    let a = snapshot(
        &[
            (":Cat", "owl:disjointWith", ":Dog"),
            ("_:x", "rdf:type", ":Cat"),
        ],
        &[],
    );
    let b = snapshot(&[("_:x", "rdf:type", ":Dog")], &[]);
    let out = integrate(&a, &b, &[], &IntegrateOptions::new()).unwrap();
    assert_eq!(out.report.inconsistencies, 0);
    assert!(holds(
        &reason(&out.snapshot, Profile::OwlRl),
        ("_:xx1", "rdf:type", ":Dog")
    ));
    // The same label for two anonymous superclasses: they conflict only through the alignment,
    // and the conflict names the nodes of the integrated snapshot.
    let a = snapshot(
        &[
            (":A", "rdfs:subClassOf", "_:x"),
            ("_:x", "rdfs:subClassOf", ":P"),
        ],
        &[],
    );
    let b = snapshot(
        &[
            (":B", "rdfs:subClassOf", "_:x"),
            ("_:x", "rdfs:subClassOf", ":Q"),
            (":P", "owl:disjointWith", ":Q"),
        ],
        &[],
    );
    let same = [eq(":A", ":B", 1.0)];
    let fix = repair(&a, &b, &same, &RepairOptions::new()).unwrap();
    assert!(fix.preexisting.is_empty());
    assert_eq!(fix.unsatisfiable, [id(":A"), id(":B")]);
    let options = IntegrateOptions::new().with_repair(false);
    let integrated = integrate(&a, &b, &same, &options).unwrap().snapshot;
    let view = crate::rdf::RdfView::new(&integrated).unwrap();
    let mut blank = BTreeSet::new();
    for step in &fix.conflicts[0].explanation {
        if step.kind == ExplanationKind::Asserted {
            let [s, p, o] = &step.fact[..] else {
                panic!("{step:?}")
            };
            assert!(view.contains(s, p, o, None), "{step:?}");
            blank.extend([s, o].into_iter().filter(|n| n.starts_with("_:")).cloned());
        }
    }
    assert_eq!(blank, BTreeSet::from(["_:x".into(), "_:xx1".into()]));
    // Labels that look like those of new nodes stay apart as well.
    let hash = format!("_:b{}", "0123456789abcdef".repeat(2));
    let labels = ["", "x0", "x1", "x01", "x1_1", "_1", "_01", "x", "_"].map(|l| hash.clone() + l);
    let labels = [
        labels.to_vec(),
        ["_:x", "_:xx1", "_:xx2"].map(String::from).into(),
    ]
    .concat();
    let types: Vec<_> = labels.iter().map(|l| (&**l, "rdf:type", ":P")).collect();
    let twice = union(&snapshot(&types, &[]), &snapshot(&types, &[]));
    assert_eq!(blank_nodes(&twice.unwrap()), 2 * labels.len());
}

#[test]
fn versions_share_a_blank_node_wherever_it_is_now() {
    use crate::rdf::{Format, ParseOptions, append_into, parse};
    let trig = |doc: &str| parse(doc, Format::TriG, &ParseOptions::default(), "").unwrap();
    // Parallel edges `(subject, object, key)`.
    type Quads = BTreeSet<[String; 3]>;
    let quads = |s: &Snapshot| -> Quads {
        let quads = RdfView::new(s).unwrap().quads();
        let quads = quads.iter().map(|q| [q.subject(), q.object(), q.key()]);
        quads.map(|q| q.map(str::to_owned)).collect()
    };
    let change = |s: &Snapshot, gone: [&str; 3], new: [&str; 3]| {
        let mut g = s.branch();
        put(&mut g, new[0], new[2], new[1]);
        let both = g.commit("one more");
        g.remove_parallel_edge(gone[0], gone[1], gone[2]).unwrap();
        for n in &gone[..2] {
            let at = g.find(n).unwrap();
            if g.state.out(at).is_empty() && g.state.inc(at).is_empty() {
                g.remove_node(n).unwrap();
            }
        }
        [both, g.commit("one less")]
    };
    let options = IntegrateOptions::new().with_repair(false);
    let integrated = |a: &Snapshot, b: &Snapshot| {
        let out = integrate(a, b, &[], &options).unwrap();
        out.snapshot
    };
    // In both orders, the triples of both sides with the blank nodes that they have there.
    let one = |a: &Snapshot, b: &Snapshot| {
        for (a, b) in [(a, b), (b, a)] {
            assert_eq!(quads(&integrated(a, b)), &quads(a) | &quads(b));
        }
    };

    // A graph gets another triple and loses the one that it had, on one side or on both.
    let doc = "_:g { <urn:a> <urn:p> <urn:b> }";
    let s = trig(doc);
    let name = RdfView::new(&s).unwrap().graph_names().remove(0);
    let key = |p: &str| edge_key(p, Some(&name));
    let old = ["urn:a", "urn:b", &key("urn:p")];
    let [u, t] = change(&s, old, ["urn:a", "urn:b", &key("urn:q")]);
    let [_, v] = change(&s, old, ["urn:c", "urn:b", &key("urn:r")]);
    for (a, b) in [(&s, &t), (&u, &t), (&t, &v), (&u, &v), (&s, &v)] {
        one(a, b);
        let names = RdfView::new(&integrated(a, b)).unwrap().graph_names();
        assert_eq!(names, std::slice::from_ref(&name));
    }
    // A blank node goes from a triple into a triple term and into the name of a graph.
    let x = trig("_:x <urn:p> <urn:b> .");
    let node = x.nodes().into_iter().find(|n| n.starts_with("_:")).unwrap();
    let old = [&*node, "urn:b", "urn:p"];
    let term = format!("<<( {node} <urn:p> <urn:b> )>>");
    let named = edge_key("urn:p", Some(&node));
    let places = [
        ["urn:a", &term, "urn:says"],
        ["urn:a", "urn:b", &named],
        ["urn:a", &node, "urn:knows"],
    ];
    let moved = places.map(|new| change(&x, old, new)[1].clone());
    for (i, a) in moved.iter().enumerate() {
        one(&x, a);
        moved[i + 1..].iter().for_each(|b| one(a, b));
    }

    // What a side has got by a merge is common, too, although no ancestor of it has that.
    let root = trig("<urn:a> <urn:p> <urn:b> .");
    let with = |s: &Snapshot, doc: &str| {
        let mut g = s.branch();
        append_into(&mut g, doc, Format::TriG, &ParseOptions::default()).unwrap();
        g.commit("")
    };
    let feature = with(&root, doc);
    let merged = crate::merge(&with(&root, "<urn:c> <urn:p> 1 ."), &feature, "").unwrap();
    let later = with(&feature, "<urn:c> <urn:p> 2 .");
    one(&merged, &later);
    assert_eq!(blank_nodes(&integrated(&merged, &later)), 1);

    // What two sides have got on their own is not, whether they are versions of one ontology or not.
    let other = with(&root, doc);
    for (a, b) in [(&feature, &other), (&s, &trig(doc)), (&t, &trig(doc))] {
        for (a, b) in [(a, b), (b, a)] {
            assert_eq!(blank_nodes(&integrated(a, b)), 2);
        }
    }
}

/// Statements that share few forms, so that documents of them have many isomorphic parts; every
/// blank node label starts with `scope`.
fn random_document(rng: &mut Rng, scope: &str, statements: usize) -> String {
    let forms = [
        "_:N a :Person .",
        "_:N a :Person ; :knows _:Nb . _:Nb :knows _:N .",
        "_:N a :Person {| :since 1 |} .",
        ":Cat :eats ( :Fish _:N ) .",
        ":Cat :says <<( _:N :is :Tame )>> .",
        "_:N { :Cat :eats :Fish }",
        "_:N { _:N :knows :Cat }",
        ":Cat :eats :Fish .",
        "_:N :knows <<( :Cat :says <<( _:Nb :is _:N )>> )>> .",
    ];
    let mut out = format!("PREFIX : <{EX}>\n");
    for i in 0..statements {
        let form = forms[rng.below(forms.len() as u64) as usize];
        out += &form.replace("_:N", &format!("_:{scope}{i}"));
        out.push('\n');
    }
    out
}

#[test]
fn unions_are_rdf_merges() {
    use crate::rdf::{Format, ParseOptions, load_into, parse_dataset, to_dataset};
    let mut rng = Rng::new(436);
    let options = ParseOptions::default();
    let mut relabelled = 0;
    for round in 0..100 {
        let [core, x, y] = ["c", "a", "b"].map(|scope| {
            let n = rng.below(12) as usize;
            random_document(&mut rng, scope, n)
        });
        // In a lineage of their own, or on branches of a version with a common part.
        let common = round % 2 == 0;
        let core = if common { core } else { String::new() };
        let mut root = Graph::new_multi(true);
        load_into(&mut root, &core, Format::TriG, &options).unwrap();
        let root = root.commit("core");
        let version = |doc: &str| {
            let mut g = if common {
                root.branch()
            } else {
                Graph::new_multi(true)
            };
            load_into(&mut g, &format!("{core}{doc}"), Format::TriG, &options).unwrap();
            g.commit("")
        };
        let (a, b) = (version(&x), version(&y));
        let plain = IntegrateOptions::new().with_repair(false);
        let merged = integrate(&a, &b, &[], &plain).unwrap().snapshot;
        // The documents have no label in common, so together they are their RDF merge.
        let expected = parse_dataset(&format!("{core}{x}{y}"), Format::TriG, None).unwrap();
        let actual = to_dataset(&merged).unwrap();
        let same = actual.is_isomorphic(&expected, &Default::default());
        assert!(same.unwrap(), "{core}\n{x}\n{y}\n{}", actual.to_nquads());
        assert_eq!(actual.blank_node_count(), expected.blank_node_count());
        // The labels are those of a parsed snapshot, and nothing of `a` changed.
        let again = crate::rdf::from_dataset(&actual, None, "").unwrap();
        assert_eq!(again.content_digest(), merged.content_digest());
        let view = crate::rdf::RdfView::new(&merged).unwrap();
        for q in crate::rdf::RdfView::new(&a).unwrap().quads() {
            let kept = view.annotations(q.subject(), q.predicate(), q.object(), q.graph());
            assert_eq!(kept.as_ref(), Some(q.annotations()), "{q:?}");
        }
        relabelled += crate::rdf::blank::standardize_apart(&a, &b).len();
        // A repair reasons over the same default graph.
        let read = union(&a, &b).unwrap();
        let read = crate::rdf::RdfView::new(&read).unwrap().quads();
        assert_eq!(read, view.graph(None));
    }
    assert!(relabelled > 100, "{relabelled}");
}

#[test]
fn integration_repairs_incoherent_alignments() {
    let a = classes(
        &[":X1", ":X2", ":X3"],
        &[(":X1", ":X2"), (":X1", ":X3")],
        &[],
    );
    let b = classes(&[":Z"], &[], &[]);
    let alignment = [
        eq(":X1", ":Z", 0.9),
        eq(":X2", ":Z", 0.5),
        eq(":X3", ":Z", 0.5),
    ];
    let out = integrate(&a, &b, &alignment, &IntegrateOptions::new()).unwrap();
    assert!(out.report.unsatisfiable.is_empty());
    assert_eq!(out.report.removed, 1);
    assert_eq!(out.correspondences.len(), 2);
    let raw = integrate(
        &a,
        &b,
        &alignment,
        &IntegrateOptions::new().with_repair(false),
    )
    .unwrap();
    assert!(!raw.report.unsatisfiable.is_empty() && raw.repair.is_none());
}

#[test]
fn ontologies_in_graphs_are_those_of_snapshots_of_their_own() {
    type Model = BTreeSet<(usize, String, String, String)>;
    // Four graphs of a dataset. Half of the names in the last two are of another namespace.
    let dataset = |rng: &mut Rng| {
        let mut g = Graph::new_multi(true);
        let mut model = Model::new();
        for _ in 0..50 {
            let (mut s, p, mut o) = random_triple(rng);
            let i = rng.below(4) as usize;
            if i > 1 && rng.below(2) == 0 {
                (s, o) = (s.replace(EX, "http://ey/"), o.replace(EX, "http://ey/"));
            }
            if put(&mut g, &s, &edge_key(&p, graph_name(i).as_deref()), &o) {
                model.insert((i, s, p, o));
            }
        }
        (g.commit("dataset"), model)
    };
    let copy = |model: &Model, graphs: &[usize]| {
        let mut g = Graph::new_multi(true);
        for (_, s, p, o) in model.iter().filter(|t| graphs.contains(&t.0)) {
            put(&mut g, s, p, o);
        }
        g.commit("copy")
    };
    let triples = |s: &Snapshot, graph: usize| -> BTreeSet<[String; 3]> {
        let quads = RdfView::new(s).unwrap().graph(graph_name(graph).as_deref());
        let ids = quads
            .iter()
            .map(|q| [q.subject(), q.predicate(), q.object()]);
        ids.map(|t| t.map(str::to_owned)).collect()
    };
    let sides: [(&[usize], &[usize]); 6] = [
        (&[0], &[2]),
        (&[1], &[2]),
        (&[1], &[1]),
        (&[3], &[0, 2]),
        (&[0, 1], &[1, 2, 3]),
        (&[1, 2], &[3]),
    ];
    let (mut aligned, mut removed) = (0, 0);
    for seed in 0..(8 / ONE_IN) as u64 {
        let mut rng = Rng::new(851 + seed);
        let (d, in_d) = dataset(&mut rng);
        let (e, in_e) = dataset(&mut rng);
        let mut same: Vec<Correspondence> = Vec::new();
        for i in 0..4 {
            let mut c = eq(&format!(":C{i}"), ":C0", 0.5 + 0.1 * i as f64);
            c.target = format!("http://ey/C{}", rng.below(POOL_CLASSES as u64));
            same.push(c);
        }
        for (at, (left, right)) in sides.iter().enumerate() {
            let (other, in_other) = [(&d, &in_d), (&e, &in_e)][(at + seed as usize) % 2];
            let what = format!("seed {seed} {left:?} {right:?}");
            let (l, r) = (selection(left), selection(right));
            let (a, b) = (copy(&in_d, left), copy(in_other, right));
            let options = AlignOptions::new().with_threshold(0.5);
            let found = align_on((&d, &l), (other, &r), &options).unwrap();
            assert_eq!(found, align(&a, &b, &options).unwrap(), "{what}");
            aligned += found.len();
            let options = RepairOptions::new();
            let fix = repair_on((&d, &l), (other, &r), &same, &options).unwrap();
            assert_eq!(fix, repair(&a, &b, &same, &options).unwrap(), "{what}");
            removed += fix.removed.len();

            let options = IntegrateOptions::new();
            let expected = integrate(&a, &b, &same, &options).unwrap();
            let options = options.with_left_graphs(l).with_right_graphs(r);
            assert_eq!(
                integrate(&d, other, &same, &options).is_ok(),
                left.len() == 1,
                "{what}"
            );
            for target in [left[0], (left[0] + 1 + seed as usize) % 4] {
                let options = options.clone().with_graph(graph_name(target).as_deref());
                let out = integrate(&d, other, &same, &options).unwrap();
                let mut all = triples(&expected.snapshot, 0);
                all.extend(triples(&d, target));
                assert_eq!(triples(&out.snapshot, target), all, "{what} {target}");
                for i in (0..4).filter(|&i| i != target) {
                    assert_eq!(triples(&out.snapshot, i), triples(&d, i), "{what} {target}");
                }
                assert_eq!(out.repair, expected.repair, "{what} {target}");
                assert_eq!(out.snapshot.parent_id(), Some(d.version_id()));
                if left.contains(&target) {
                    let mut report = out.report.clone();
                    assert_eq!(report.triples, out.snapshot.parallel_edge_count().unwrap());
                    report.triples = expected.report.triples;
                    assert_eq!(report, expected.report, "{what} {target}");
                    let (x, y) = (&out.taxonomy, &expected.taxonomy);
                    assert_eq!(x.content_digest(), y.content_digest(), "{what} {target}");
                }
            }
            // Without the argument, the named graphs of the second ontology come along.
            if *right == [0] || left.len() > 1 {
                continue;
            }
            let options = IntegrateOptions::new().with_left_graphs(selection(left));
            let out = integrate(&d, other, &[], &options).unwrap();
            for i in 0..4 {
                let mut all = triples(&d, i);
                // Another snapshot's graph with a blank name is another graph.
                if i > 0 && (i < 3 || std::ptr::eq(other, &d)) {
                    all.extend(triples(other, i));
                }
                if left[0] == i {
                    all.extend(triples(other, 0));
                }
                assert_eq!(triples(&out.snapshot, i), all, "{what} {i}");
            }
        }
    }
    assert!(aligned > 0 && removed > 0, "{aligned} {removed}");
}

#[test]
fn ontologies_in_graphs_of_one_dataset() {
    let turtle = |doc: &str| {
        let doc = format!(
            "PREFIX : <{EX}> PREFIX owl: <{OWL}> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> {doc}"
        );
        let options = crate::rdf::ParseOptions::default();
        crate::rdf::parse(&doc, crate::rdf::Format::TriG, &options, "").unwrap()
    };
    let one = |name: &str| Graphs::named(&id(name)).unwrap();
    let doc =
        |graph: &str, class: &str| format!("{graph} {{ _:x a {class} . {class} a owl:Class }}");
    let both = turtle(&(doc(":g1", ":Cat") + &doc(":g2", ":Dog")));
    let options = IntegrateOptions::new()
        .with_left_graphs(one(":g1"))
        .with_right_graphs(one(":g2"));
    // One label is one node in a dataset, and two in two snapshots.
    let blank = |out: Integration| {
        let quads = RdfView::new(&out.snapshot).unwrap().graph(Some(&id(":g1")));
        let subjects = quads.iter().map(|q| q.subject().to_owned());
        subjects
            .filter(|s| s.starts_with("_:"))
            .collect::<BTreeSet<_>>()
            .len()
    };
    assert_eq!(blank(integrate(&both, &both, &[], &options).unwrap()), 1);
    let anonymous = |graph: &str, class: &str| {
        let mut g = Graph::new_multi(true);
        put(
            &mut g,
            "_:x",
            &edge_key(&id("rdf:type"), Some(&id(graph))),
            &id(class),
        );
        g.commit("")
    };
    let (a, b) = (anonymous(":g1", ":Cat"), anonymous(":g2", ":Dog"));
    assert_eq!(blank(integrate(&a, &b, &[], &options).unwrap()), 2);

    // A graph that is not there is an empty ontology.
    let (g1, none) = (one(":g1"), one(":none"));
    let align_options = AlignOptions::new();
    for (x, y) in [(&g1, &none), (&none, &g1), (&none, &none)] {
        assert!(
            align_on((&both, x), (&both, y), &align_options)
                .unwrap()
                .is_empty()
        );
    }
    let same = [eq(":Cat", ":Dog", 0.5)];
    let empty = (&both, &none);
    let fix = repair_on(empty, empty, &same, &RepairOptions::new()).unwrap();
    assert_eq!(fix.kept, [0]);
    let options = options.with_right_graphs(none.clone());
    let out = integrate(&both, &both, &[], &options).unwrap();
    assert_eq!(out.snapshot.content_digest(), both.content_digest());
    // A graph that no graph can have as its name is an error.
    let wrong = options.with_graph(Some("\"text\""));
    let error = integrate(&both, &both, &[], &wrong).unwrap_err();
    assert!(matches!(error, crate::Error::InvalidArgument(_)), "{error}");

    // The result in a graph of its own, twice: what is there stays, and nothing is written again.
    let options = IntegrateOptions::new()
        .with_left_graphs(g1)
        .with_right_graphs(one(":g2"))
        .with_graph(Some(&id(":both")));
    let first = integrate(&both, &both, &same, &options).unwrap();
    assert_eq!(
        (first.report.written, first.report.already_asserted),
        (1, 0)
    );
    let (s, p, o) = same[0].triple(Vocabulary::Owl).unwrap();
    let view = RdfView::new(&first.snapshot).unwrap();
    assert!(view.contains(&s, &p, &o, Some(&id(":both"))));
    assert!(!view.contains(&s, &p, &o, None));
    let again = integrate(&first.snapshot, &first.snapshot, &same, &options).unwrap();
    assert_eq!(
        (again.report.written, again.report.already_asserted),
        (0, 1)
    );
    assert_eq!(
        again.snapshot.content_digest(),
        first.snapshot.content_digest()
    );
    // An annotation that the graph of the result has stays, then that of the left ontology counts.
    let noted = |graphs: &[&str]| {
        let mut g = Graph::new_multi(true);
        for n in [":Cat", ":A"] {
            g.add_node(&id(n)).unwrap();
        }
        for graph in graphs {
            let key = edge_key(&id("rdfs:subClassOf"), Some(&id(graph)));
            let by = [("by", Value::Str((*graph).into()))];
            g.add_parallel_edge(&id(":Cat"), &id(":A"), Some(&key), 1, by)
                .unwrap();
        }
        g.commit("")
    };
    for (graphs, by) in [
        (&[":g1", ":g2"][..], ":g1"),
        (&[":g1", ":g2", ":both"], ":both"),
        (&[":g2"], ":g2"),
    ] {
        let s = noted(graphs);
        let out = integrate(&s, &s, &[], &options).unwrap().snapshot;
        let quads = RdfView::new(&out).unwrap().graph(Some(&id(":both")));
        assert_eq!(quads.len(), 1);
        assert_eq!(
            quads[0].annotations().get("by"),
            Some(&Value::Str(by.into())),
            "{graphs:?}"
        );
    }
}

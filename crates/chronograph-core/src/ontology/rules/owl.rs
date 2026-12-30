//! The rules of the OWL 2 RL profile: OWL 2 Profiles §4.3, tables 4–9.

use super::RuleTable::*;
use super::{Rule, rule};

pub(super) const OWL_RULES: &[Rule] = &[
    // Table 4.
    rule(
        "eq-ref",
        Equality,
        &[
            "t(S, owl:sameAs, S) :- t(S, _, _).",
            "t(P, owl:sameAs, P) :- t(_, P, _).",
            "t(O, owl:sameAs, O) :- t(_, _, O).",
        ],
        "owl:sameAs is reflexive",
    ),
    rule(
        "eq-sym",
        Equality,
        &["t(Y, owl:sameAs, X) :- t(X, owl:sameAs, Y)."],
        "owl:sameAs is symmetric",
    ),
    rule(
        "eq-trans",
        Equality,
        &["t(X, owl:sameAs, Z) :- t(X, owl:sameAs, Y), t(Y, owl:sameAs, Z)."],
        "owl:sameAs is transitive",
    ),
    rule(
        "eq-rep-s",
        Equality,
        &["t(T, P, O) :- t(S, owl:sameAs, T), t(S, P, O)."],
        "replacement of subjects",
    ),
    rule(
        "eq-rep-p",
        Equality,
        &["t(S, Q, O) :- t(P, owl:sameAs, Q), t(S, P, O)."],
        "replacement of predicates",
    ),
    rule(
        "eq-rep-o",
        Equality,
        &["t(S, P, T) :- t(O, owl:sameAs, T), t(S, P, O)."],
        "replacement of objects",
    ),
    rule(
        "eq-diff1",
        Equality,
        &[
            "inconsistent(\"eq-diff1\", X, Y, \"\", \"\") :- t(X, owl:sameAs, Y), t(X, owl:differentFrom, Y).",
            "clash(X, Y) :- t(X, owl:sameAs, Y), literal(X, V), literal(Y, W), V != W.",
            "inconsistent(\"eq-diff1\", X, Y, \"\", \"\") :- clash(X, Y).",
        ],
        "owl:sameAs and owl:differentFrom, or two literals with different values (dt-diff): (x, y)",
    ),
    rule(
        "eq-diff2",
        Equality,
        &[
            "inconsistent(\"eq-diff2\", X, A, B, \"\") :- t(X, rdf:type, owl:AllDifferent), t(X, owl:members, L), lpair(L, A, B), t(A, owl:sameAs, B).",
        ],
        "owl:AllDifferent with owl:members: (x, zi, zj)",
    ),
    rule(
        "eq-diff3",
        Equality,
        &[
            "inconsistent(\"eq-diff3\", X, A, B, \"\") :- t(X, rdf:type, owl:AllDifferent), t(X, owl:distinctMembers, L), lpair(L, A, B), t(A, owl:sameAs, B).",
        ],
        "owl:AllDifferent with owl:distinctMembers: (x, zi, zj)",
    ),
    // Table 5.
    rule(
        "prp-ap",
        Properties,
        &[
            "t(rdfs:label, rdf:type, owl:AnnotationProperty).",
            "t(rdfs:comment, rdf:type, owl:AnnotationProperty).",
            "t(rdfs:seeAlso, rdf:type, owl:AnnotationProperty).",
            "t(rdfs:isDefinedBy, rdf:type, owl:AnnotationProperty).",
            "t(owl:deprecated, rdf:type, owl:AnnotationProperty).",
            "t(owl:versionInfo, rdf:type, owl:AnnotationProperty).",
            "t(owl:priorVersion, rdf:type, owl:AnnotationProperty).",
            "t(owl:backwardCompatibleWith, rdf:type, owl:AnnotationProperty).",
            "t(owl:incompatibleWith, rdf:type, owl:AnnotationProperty).",
        ],
        "the nine built-in annotation properties",
    ),
    rule(
        "prp-dom",
        Properties,
        &["t(X, rdf:type, C) :- t(P, rdfs:domain, C), t(X, P, _)."],
        "domains",
    ),
    rule(
        "prp-rng",
        Properties,
        &["t(Y, rdf:type, C) :- t(P, rdfs:range, C), t(_, P, Y)."],
        "ranges",
    ),
    rule(
        "prp-fp",
        Properties,
        &[
            "t(Y1, owl:sameAs, Y2) :- t(P, rdf:type, owl:FunctionalProperty), t(X, P, Y1), t(X, P, Y2).",
        ],
        "functional properties",
    ),
    rule(
        "prp-ifp",
        Properties,
        &[
            "t(X1, owl:sameAs, X2) :- t(P, rdf:type, owl:InverseFunctionalProperty), t(X1, P, Y), t(X2, P, Y).",
        ],
        "inverse-functional properties",
    ),
    rule(
        "prp-irp",
        Properties,
        &[
            "inconsistent(\"prp-irp\", X, P, \"\", \"\") :- t(P, rdf:type, owl:IrreflexiveProperty), t(X, P, X).",
            "inconsistent(\"prp-irp\", X, owl:differentFrom, \"\", \"\") :- about(owl:differentFrom, rdf:type, owl:IrreflexiveProperty), clash(X, _).",
        ],
        "irreflexive properties: (x, p)",
    ),
    rule(
        "prp-symp",
        Properties,
        &["t(Y, P, X) :- t(P, rdf:type, owl:SymmetricProperty), t(X, P, Y)."],
        "symmetric properties",
    ),
    rule(
        "prp-asyp",
        Properties,
        &[
            "inconsistent(\"prp-asyp\", X, P, Y, \"\") :- t(P, rdf:type, owl:AsymmetricProperty), t(X, P, Y), t(Y, P, X).",
        ],
        "asymmetric properties: (x, p, y)",
    ),
    rule(
        "prp-trp",
        Properties,
        &["t(X, P, Z) :- t(P, rdf:type, owl:TransitiveProperty), t(X, P, Y), t(Y, P, Z)."],
        "transitive properties",
    ),
    rule(
        "prp-spo1",
        Properties,
        &["t(X, Q, Y) :- t(P, rdfs:subPropertyOf, Q), t(X, P, Y)."],
        "subproperties",
    ),
    rule(
        "prp-spo2",
        Properties,
        &[
            "chainhead(L) :- t(_, owl:propertyChainAxiom, L).",
            "chain(U, C, V) :- chainhead(L), lcell(L, C), t(C, rdf:first, P), t(C, rdf:rest, rdf:nil), t(U, P, V).",
            "chain(U, C, W) :- chainhead(L), lcell(L, C), t(C, rdf:first, P), t(C, rdf:rest, D), chain(V, D, W), t(U, P, V).",
            "t(U, P, V) :- t(P, owl:propertyChainAxiom, L), chain(U, L, V).",
        ],
        "property chains",
    ),
    rule(
        "prp-eqp1",
        Properties,
        &["t(X, Q, Y) :- t(P, owl:equivalentProperty, Q), t(X, P, Y)."],
        "equivalent properties",
    ),
    rule(
        "prp-eqp2",
        Properties,
        &["t(X, P, Y) :- t(P, owl:equivalentProperty, Q), t(X, Q, Y)."],
        "equivalent properties",
    ),
    rule(
        "prp-pdw",
        Properties,
        &[
            "inconsistent(\"prp-pdw\", X, P1, P2, Y) :- t(P1, owl:propertyDisjointWith, P2), t(X, P1, Y), t(X, P2, Y).",
            "inconsistent(\"prp-pdw\", X, owl:differentFrom, owl:sameAs, Y) :- about(owl:differentFrom, owl:propertyDisjointWith, owl:sameAs), clash(X, Y).",
            "inconsistent(\"prp-pdw\", X, owl:sameAs, owl:differentFrom, Y) :- about(owl:sameAs, owl:propertyDisjointWith, owl:differentFrom), clash(X, Y).",
        ],
        "disjoint properties: (x, p1, p2, y)",
    ),
    rule(
        "prp-adp",
        Properties,
        &[
            "inconsistent(\"prp-adp\", U, P1, P2, V) :- t(X, rdf:type, owl:AllDisjointProperties), t(X, owl:members, L), lpair(L, P1, P2), t(U, P1, V), t(U, P2, V).",
        ],
        "owl:AllDisjointProperties: (u, pi, pj, v)",
    ),
    rule(
        "prp-inv1",
        Properties,
        &["t(Y, Q, X) :- t(P, owl:inverseOf, Q), t(X, P, Y)."],
        "inverse properties",
    ),
    rule(
        "prp-inv2",
        Properties,
        &["t(Y, P, X) :- t(P, owl:inverseOf, Q), t(X, Q, Y)."],
        "inverse properties",
    ),
    rule(
        "prp-key",
        Properties,
        &[
            "keymatch(C, X, Y, K) :- t(C, owl:hasKey, L), lcell(L, K), t(K, rdf:first, P), t(K, rdf:rest, rdf:nil), t(X, rdf:type, C), t(X, P, Z), t(Y, P, Z), t(Y, rdf:type, C).",
            "keymatch(C, X, Y, K) :- t(C, owl:hasKey, L), lcell(L, K), t(K, rdf:first, P), t(K, rdf:rest, D), keymatch(C, X, Y, D), t(X, P, Z), t(Y, P, Z).",
            "t(X, owl:sameAs, Y) :- t(C, owl:hasKey, L), keymatch(C, X, Y, L).",
        ],
        "keys",
    ),
    rule(
        "prp-npa1",
        Properties,
        &[
            "inconsistent(\"prp-npa1\", X, I1, P, I2) :- t(X, owl:sourceIndividual, I1), t(X, owl:assertionProperty, P), t(X, owl:targetIndividual, I2), t(I1, P, I2).",
        ],
        "negative object property assertions: (x, i1, p, i2)",
    ),
    rule(
        "prp-npa2",
        Properties,
        &[
            "inconsistent(\"prp-npa2\", X, I, P, V) :- t(X, owl:sourceIndividual, I), t(X, owl:assertionProperty, P), t(X, owl:targetValue, V), t(I, P, V).",
        ],
        "negative data property assertions: (x, i, p, lt)",
    ),
    // Table 6.
    rule(
        "cls-thing",
        Classes,
        &["t(owl:Thing, rdf:type, owl:Class)."],
        "owl:Thing is a class",
    ),
    rule(
        "cls-nothing1",
        Classes,
        &["t(owl:Nothing, rdf:type, owl:Class)."],
        "owl:Nothing is a class",
    ),
    rule(
        "cls-nothing2",
        Classes,
        &["inconsistent(\"cls-nothing2\", X, \"\", \"\", \"\") :- t(X, rdf:type, owl:Nothing)."],
        "members of owl:Nothing: (x)",
    ),
    rule(
        "cls-int1",
        Classes,
        &[
            "inthead(L) :- t(_, owl:intersectionOf, L).",
            "inall(Y, C) :- inthead(L), lcell(L, C), t(C, rdf:first, D), t(C, rdf:rest, rdf:nil), t(Y, rdf:type, D).",
            "inall(Y, C) :- inthead(L), lcell(L, C), t(C, rdf:first, D), t(C, rdf:rest, E), inall(Y, E), t(Y, rdf:type, D).",
            "t(Y, rdf:type, I) :- t(I, owl:intersectionOf, L), inall(Y, L).",
        ],
        "members of every conjunct are members of the intersection",
    ),
    rule(
        "cls-int2",
        Classes,
        &["t(Y, rdf:type, D) :- t(I, owl:intersectionOf, L), lmember(L, D), t(Y, rdf:type, I)."],
        "members of an intersection are members of its conjuncts",
    ),
    rule(
        "cls-uni",
        Classes,
        &["t(Y, rdf:type, U) :- t(U, owl:unionOf, L), lmember(L, D), t(Y, rdf:type, D)."],
        "members of a disjunct are members of the union",
    ),
    rule(
        "cls-com",
        Classes,
        &[
            "inconsistent(\"cls-com\", X, C1, C2, \"\") :- t(C1, owl:complementOf, C2), t(X, rdf:type, C1), t(X, rdf:type, C2).",
        ],
        "a member of a class and its complement: (x, c1, c2)",
    ),
    rule(
        "cls-svf1",
        Classes,
        &[
            "t(U, rdf:type, X) :- t(X, owl:someValuesFrom, Y), t(X, owl:onProperty, P), t(U, P, V), t(V, rdf:type, Y).",
        ],
        "existential restrictions",
    ),
    rule(
        "cls-svf2",
        Classes,
        &[
            "t(U, rdf:type, X) :- t(X, owl:someValuesFrom, owl:Thing), t(X, owl:onProperty, P), t(U, P, _).",
        ],
        "existential restrictions on owl:Thing",
    ),
    rule(
        "cls-avf",
        Classes,
        &[
            "t(V, rdf:type, Y) :- t(X, owl:allValuesFrom, Y), t(X, owl:onProperty, P), t(U, rdf:type, X), t(U, P, V).",
        ],
        "universal restrictions",
    ),
    rule(
        "cls-hv1",
        Classes,
        &["t(U, P, Y) :- t(X, owl:hasValue, Y), t(X, owl:onProperty, P), t(U, rdf:type, X)."],
        "value restrictions",
    ),
    rule(
        "cls-hv2",
        Classes,
        &["t(U, rdf:type, X) :- t(X, owl:hasValue, Y), t(X, owl:onProperty, P), t(U, P, Y)."],
        "value restrictions",
    ),
    rule(
        "cls-maxc1",
        Classes,
        &[concat!(
            "inconsistent(\"cls-maxc1\", U, X, P, Y) :- t(X, owl:maxCardinality, N), literal(N, ",
            zero!(),
            "), t(X, owl:onProperty, P), t(U, rdf:type, X), t(U, P, Y)."
        )],
        "maximum cardinality 0: (u, x, p, y)",
    ),
    rule(
        "cls-maxc2",
        Classes,
        &[concat!(
            "t(Y1, owl:sameAs, Y2) :- t(X, owl:maxCardinality, N), literal(N, ",
            one!(),
            "), t(X, owl:onProperty, P), t(U, rdf:type, X), t(U, P, Y1), t(U, P, Y2)."
        )],
        "maximum cardinality 1",
    ),
    rule(
        "cls-maxqc1",
        Classes,
        &[concat!(
            "inconsistent(\"cls-maxqc1\", U, X, P, Y) :- t(X, owl:maxQualifiedCardinality, N), literal(N, ",
            zero!(),
            "), t(X, owl:onProperty, P), t(X, owl:onClass, C), t(U, rdf:type, X), t(U, P, Y), t(Y, rdf:type, C)."
        )],
        "maximum qualified cardinality 0: (u, x, p, y)",
    ),
    rule(
        "cls-maxqc2",
        Classes,
        &[concat!(
            "inconsistent(\"cls-maxqc2\", U, X, P, Y) :- t(X, owl:maxQualifiedCardinality, N), literal(N, ",
            zero!(),
            "), t(X, owl:onProperty, P), t(X, owl:onClass, owl:Thing), t(U, rdf:type, X), t(U, P, Y)."
        )],
        "maximum qualified cardinality 0 on owl:Thing: (u, x, p, y)",
    ),
    rule(
        "cls-maxqc3",
        Classes,
        &[concat!(
            "t(Y1, owl:sameAs, Y2) :- t(X, owl:maxQualifiedCardinality, N), literal(N, ",
            one!(),
            "), t(X, owl:onProperty, P), t(X, owl:onClass, C), t(U, rdf:type, X), t(U, P, Y1), t(Y1, rdf:type, C), t(U, P, Y2), t(Y2, rdf:type, C)."
        )],
        "maximum qualified cardinality 1",
    ),
    rule(
        "cls-maxqc4",
        Classes,
        &[concat!(
            "t(Y1, owl:sameAs, Y2) :- t(X, owl:maxQualifiedCardinality, N), literal(N, ",
            one!(),
            "), t(X, owl:onProperty, P), t(X, owl:onClass, owl:Thing), t(U, rdf:type, X), t(U, P, Y1), t(U, P, Y2)."
        )],
        "maximum qualified cardinality 1 on owl:Thing",
    ),
    rule(
        "cls-oo",
        Classes,
        &["t(Y, rdf:type, C) :- t(C, owl:oneOf, L), lmember(L, Y)."],
        "enumerations",
    ),
    // Table 7.
    rule(
        "cax-sco",
        ClassAxioms,
        &["t(X, rdf:type, D) :- t(C, rdfs:subClassOf, D), t(X, rdf:type, C)."],
        "subclass membership",
    ),
    rule(
        "cax-eqc1",
        ClassAxioms,
        &["t(X, rdf:type, D) :- t(C, owl:equivalentClass, D), t(X, rdf:type, C)."],
        "equivalent classes",
    ),
    rule(
        "cax-eqc2",
        ClassAxioms,
        &["t(X, rdf:type, C) :- t(C, owl:equivalentClass, D), t(X, rdf:type, D)."],
        "equivalent classes",
    ),
    rule(
        "cax-dw",
        ClassAxioms,
        &[
            "inconsistent(\"cax-dw\", X, C1, C2, \"\") :- t(C1, owl:disjointWith, C2), t(X, rdf:type, C1), t(X, rdf:type, C2).",
        ],
        "a member of two disjoint classes: (x, c1, c2)",
    ),
    rule(
        "cax-adc",
        ClassAxioms,
        &[
            "inconsistent(\"cax-adc\", Z, C1, C2, \"\") :- t(X, rdf:type, owl:AllDisjointClasses), t(X, owl:members, L), lpair(L, C1, C2), t(Z, rdf:type, C1), t(Z, rdf:type, C2).",
        ],
        "owl:AllDisjointClasses: (z, ci, cj)",
    ),
    // Table 8. `datatype(D)`: a datatype whose value space is known.
    rule(
        "dt-type1",
        Datatypes,
        &[
            "t(rdf:PlainLiteral, rdf:type, rdfs:Datatype).",
            "t(rdf:XMLLiteral, rdf:type, rdfs:Datatype).",
            "t(rdfs:Literal, rdf:type, rdfs:Datatype).",
            "t(xsd:decimal, rdf:type, rdfs:Datatype).",
            "t(xsd:integer, rdf:type, rdfs:Datatype).",
            "t(xsd:nonNegativeInteger, rdf:type, rdfs:Datatype).",
            "t(xsd:nonPositiveInteger, rdf:type, rdfs:Datatype).",
            "t(xsd:positiveInteger, rdf:type, rdfs:Datatype).",
            "t(xsd:negativeInteger, rdf:type, rdfs:Datatype).",
            "t(xsd:long, rdf:type, rdfs:Datatype).",
            "t(xsd:int, rdf:type, rdfs:Datatype).",
            "t(xsd:short, rdf:type, rdfs:Datatype).",
            "t(xsd:byte, rdf:type, rdfs:Datatype).",
            "t(xsd:unsignedLong, rdf:type, rdfs:Datatype).",
            "t(xsd:unsignedInt, rdf:type, rdfs:Datatype).",
            "t(xsd:unsignedShort, rdf:type, rdfs:Datatype).",
            "t(xsd:unsignedByte, rdf:type, rdfs:Datatype).",
            "t(xsd:float, rdf:type, rdfs:Datatype).",
            "t(xsd:double, rdf:type, rdfs:Datatype).",
            "t(xsd:string, rdf:type, rdfs:Datatype).",
            "t(xsd:normalizedString, rdf:type, rdfs:Datatype).",
            "t(xsd:token, rdf:type, rdfs:Datatype).",
            "t(xsd:language, rdf:type, rdfs:Datatype).",
            "t(xsd:Name, rdf:type, rdfs:Datatype).",
            "t(xsd:NCName, rdf:type, rdfs:Datatype).",
            "t(xsd:NMTOKEN, rdf:type, rdfs:Datatype).",
            "t(xsd:boolean, rdf:type, rdfs:Datatype).",
            "t(xsd:hexBinary, rdf:type, rdfs:Datatype).",
            "t(xsd:base64Binary, rdf:type, rdfs:Datatype).",
            "t(xsd:anyURI, rdf:type, rdfs:Datatype).",
            "t(xsd:dateTime, rdf:type, rdfs:Datatype).",
            "t(xsd:dateTimeStamp, rdf:type, rdfs:Datatype).",
            "t(xsd:date, rdf:type, rdfs:Datatype).",
            "t(rdf:langString, rdf:type, rdfs:Datatype).",
            "t(rdf:dirLangString, rdf:type, rdfs:Datatype).",
        ],
        "the datatypes of OWL 2 RL, xsd:date, rdf:langString and rdf:dirLangString are datatypes",
    ),
    // `typed(D)`: some rule can read which literals are values of `D`, because a triple says
    // something about `D` besides what holds for every datatype, or something about rdf:type.
    rule(
        "dt-type2",
        Datatypes,
        &[
            "datatype(rdf:PlainLiteral).",
            "datatype(rdfs:Literal).",
            "datatype(xsd:decimal).",
            "datatype(xsd:integer).",
            "datatype(xsd:nonNegativeInteger).",
            "datatype(xsd:nonPositiveInteger).",
            "datatype(xsd:positiveInteger).",
            "datatype(xsd:negativeInteger).",
            "datatype(xsd:long).",
            "datatype(xsd:int).",
            "datatype(xsd:short).",
            "datatype(xsd:byte).",
            "datatype(xsd:unsignedLong).",
            "datatype(xsd:unsignedInt).",
            "datatype(xsd:unsignedShort).",
            "datatype(xsd:unsignedByte).",
            "datatype(xsd:float).",
            "datatype(xsd:double).",
            "datatype(xsd:string).",
            "datatype(xsd:boolean).",
            "datatype(xsd:dateTime).",
            "datatype(xsd:dateTimeStamp).",
            "datatype(xsd:date).",
            "datatype(rdf:langString).",
            "datatype(rdf:dirLangString).",
            "typed(D) :- datatype(D), t(D, P, _), P != rdf:type, P != owl:sameAs.",
            "typed(D) :- datatype(D), t(D, owl:sameAs, E), D != E.",
            "typed(D) :- datatype(D), t(_, P, D), P != rdf:type, P != owl:sameAs, P != rdfs:range.",
            "typed(D) :- datatype(D), t(rdf:type, P, _), P != owl:sameAs.",
            "typed(D) :- datatype(D), t(_, P, rdf:type), P != owl:sameAs.",
            "t(X, rdf:type, D) :- typed(D), literal(X, V), in_datatype(V, D).",
            "t(Y, rdf:type, D) :- t(X, owl:sameAs, Y), literal(X, V), !starts_with(Y, \"\\\"\"), datatype(D), in_datatype(V, D).",
        ],
        "a literal is a value of every datatype whose value space contains its data value (derived \
         where a rule can read it)",
    ),
    rule(
        "dt-eq",
        Datatypes,
        &["t(X, owl:sameAs, Y) :- literal(X, V), literal(Y, V), X != Y."],
        "literals with the same data value are the same",
    ),
    // There are always two different literals, so eq-ref holds for the predicate in every graph, and
    // each literal is in its domain and its range.
    // `denotes(Y, V)`: `Y` is no literal, but the same as one with the value `V`. There are few of
    // these. Without a relation of its own, a new literal would be compared with every owl:sameAs.
    // `about`: the triples about the property, which are few, so that the rules after them do not have
    // to look at all others. `paired(P)`: some rule can read which literals are different, because an
    // axiom gives owl:differentFrom to a rule for any property. Another name of the property is such an
    // axiom, for eq-rep-p: the name can be one that rules read, like owl:sameAs. That the property is
    // irreflexive or excludes owl:sameAs may stand in any ontology: prp-irp and prp-pdw read `clash`.
    rule(
        "dt-diff",
        Datatypes,
        &[
            "t(owl:differentFrom, owl:sameAs, owl:differentFrom).",
            "denotes(Y, V) :- t(X, owl:sameAs, Y), literal(X, V), !starts_with(Y, \"\\\"\").",
            "t(Y, owl:differentFrom, Z) :- denotes(Y, V), literal(Z, W), V != W.",
            "t(Z, owl:differentFrom, Y) :- denotes(Y, V), literal(Z, W), V != W.",
            "about(owl:differentFrom, P, O) :- t(owl:differentFrom, P, O).",
            "about(S, P, owl:differentFrom) :- t(S, P, owl:differentFrom).",
            "t(X, rdf:type, C) :- about(owl:differentFrom, rdfs:domain, C), literal(X, _).",
            "t(X, rdf:type, C) :- about(owl:differentFrom, rdfs:range, C), literal(X, _).",
            "paired(owl:differentFrom) :- about(owl:differentFrom, owl:sameAs, P), P != owl:differentFrom.",
            "paired(owl:differentFrom) :- about(owl:differentFrom, rdfs:subPropertyOf, P), P != owl:differentFrom.",
            "paired(owl:differentFrom) :- about(owl:differentFrom, owl:inverseOf, P), P != owl:differentFrom.",
            "paired(owl:differentFrom) :- about(P, owl:inverseOf, owl:differentFrom), P != owl:differentFrom.",
            "paired(owl:differentFrom) :- about(owl:differentFrom, owl:propertyDisjointWith, P), P != owl:sameAs.",
            "paired(owl:differentFrom) :- about(P, owl:propertyDisjointWith, owl:differentFrom), P != owl:sameAs.",
            "paired(owl:differentFrom) :- about(owl:differentFrom, rdf:type, owl:FunctionalProperty).",
            "paired(owl:differentFrom) :- about(owl:differentFrom, rdf:type, owl:InverseFunctionalProperty).",
            "paired(owl:differentFrom) :- about(owl:differentFrom, rdf:type, owl:AsymmetricProperty).",
            "paired(owl:differentFrom) :- about(owl:differentFrom, rdf:type, owl:TransitiveProperty).",
            "paired(owl:differentFrom) :- about(_, rdf:first, owl:differentFrom).",
            "paired(owl:differentFrom) :- about(_, owl:onProperty, owl:differentFrom).",
            "paired(owl:differentFrom) :- about(_, owl:assertionProperty, owl:differentFrom).",
            "t(X, owl:differentFrom, Y) :- paired(owl:differentFrom), literal(X, V), literal(Y, W), V != W.",
        ],
        "literals with different data values are different (between two literals, derived where an \
         axiom uses owl:differentFrom or a rule of one's own reads it; \
         eq-diff1, prp-irp and prp-pdw compare the values)",
    ),
    rule(
        "dt-not-type",
        Datatypes,
        &[
            "inconsistent(\"dt-not-type\", X, D, \"\", \"\") :- t(X, rdf:type, D), datatype(D), literal(X, V), !in_datatype(V, D).",
            "inconsistent(\"dt-not-type\", X, D, \"\", \"\") :- triple(_, _, X), illtyped(X, D).",
        ],
        "a literal typed with a datatype whose value space does not contain its data value, or \
         whose lexical form its own datatype does not have: (lt, dt)",
    ),
    // Table 9.
    rule(
        "scm-cls",
        Schema,
        &[
            "t(C, rdfs:subClassOf, C) :- t(C, rdf:type, owl:Class).",
            "t(C, owl:equivalentClass, C) :- t(C, rdf:type, owl:Class).",
            "t(C, rdfs:subClassOf, owl:Thing) :- t(C, rdf:type, owl:Class).",
            "t(owl:Nothing, rdfs:subClassOf, C) :- t(C, rdf:type, owl:Class).",
        ],
        "every class lies between owl:Nothing and owl:Thing",
    ),
    rule(
        "scm-sco",
        Schema,
        &["t(C1, rdfs:subClassOf, C3) :- t(C1, rdfs:subClassOf, C2), t(C2, rdfs:subClassOf, C3)."],
        "rdfs:subClassOf is transitive",
    ),
    rule(
        "scm-eqc1",
        Schema,
        &[
            "t(C1, rdfs:subClassOf, C2) :- t(C1, owl:equivalentClass, C2).",
            "t(C2, rdfs:subClassOf, C1) :- t(C1, owl:equivalentClass, C2).",
        ],
        "equivalent classes are mutual subclasses",
    ),
    rule(
        "scm-eqc2",
        Schema,
        &[
            "t(C1, owl:equivalentClass, C2) :- t(C1, rdfs:subClassOf, C2), t(C2, rdfs:subClassOf, C1).",
        ],
        "mutual subclasses are equivalent",
    ),
    rule(
        "scm-op",
        Schema,
        &[
            "t(P, rdfs:subPropertyOf, P) :- t(P, rdf:type, owl:ObjectProperty).",
            "t(P, owl:equivalentProperty, P) :- t(P, rdf:type, owl:ObjectProperty).",
        ],
        "object properties are their own subproperties",
    ),
    rule(
        "scm-dp",
        Schema,
        &[
            "t(P, rdfs:subPropertyOf, P) :- t(P, rdf:type, owl:DatatypeProperty).",
            "t(P, owl:equivalentProperty, P) :- t(P, rdf:type, owl:DatatypeProperty).",
        ],
        "data properties are their own subproperties",
    ),
    rule(
        "scm-spo",
        Schema,
        &[
            "t(P1, rdfs:subPropertyOf, P3) :- t(P1, rdfs:subPropertyOf, P2), t(P2, rdfs:subPropertyOf, P3).",
        ],
        "rdfs:subPropertyOf is transitive",
    ),
    rule(
        "scm-eqp1",
        Schema,
        &[
            "t(P1, rdfs:subPropertyOf, P2) :- t(P1, owl:equivalentProperty, P2).",
            "t(P2, rdfs:subPropertyOf, P1) :- t(P1, owl:equivalentProperty, P2).",
        ],
        "equivalent properties are mutual subproperties",
    ),
    rule(
        "scm-eqp2",
        Schema,
        &[
            "t(P1, owl:equivalentProperty, P2) :- t(P1, rdfs:subPropertyOf, P2), t(P2, rdfs:subPropertyOf, P1).",
        ],
        "mutual subproperties are equivalent",
    ),
    rule(
        "scm-dom1",
        Schema,
        &["t(P, rdfs:domain, C2) :- t(P, rdfs:domain, C1), t(C1, rdfs:subClassOf, C2)."],
        "domains widen along subclasses",
    ),
    rule(
        "scm-dom2",
        Schema,
        &["t(P1, rdfs:domain, C) :- t(P2, rdfs:domain, C), t(P1, rdfs:subPropertyOf, P2)."],
        "subproperties inherit domains",
    ),
    rule(
        "scm-rng1",
        Schema,
        &["t(P, rdfs:range, C2) :- t(P, rdfs:range, C1), t(C1, rdfs:subClassOf, C2)."],
        "ranges widen along subclasses",
    ),
    rule(
        "scm-rng2",
        Schema,
        &["t(P1, rdfs:range, C) :- t(P2, rdfs:range, C), t(P1, rdfs:subPropertyOf, P2)."],
        "subproperties inherit ranges",
    ),
    rule(
        "scm-hv",
        Schema,
        &[
            "t(C1, rdfs:subClassOf, C2) :- t(C1, owl:hasValue, I), t(C1, owl:onProperty, P1), t(C2, owl:hasValue, I), t(C2, owl:onProperty, P2), t(P1, rdfs:subPropertyOf, P2).",
        ],
        "value restrictions along subproperties",
    ),
    rule(
        "scm-svf1",
        Schema,
        &[
            "t(C1, rdfs:subClassOf, C2) :- t(C1, owl:someValuesFrom, Y1), t(C1, owl:onProperty, P), t(C2, owl:someValuesFrom, Y2), t(C2, owl:onProperty, P), t(Y1, rdfs:subClassOf, Y2).",
        ],
        "existential restrictions along subclasses",
    ),
    rule(
        "scm-svf2",
        Schema,
        &[
            "t(C1, rdfs:subClassOf, C2) :- t(C1, owl:someValuesFrom, Y), t(C1, owl:onProperty, P1), t(C2, owl:someValuesFrom, Y), t(C2, owl:onProperty, P2), t(P1, rdfs:subPropertyOf, P2).",
        ],
        "existential restrictions along subproperties",
    ),
    rule(
        "scm-avf1",
        Schema,
        &[
            "t(C1, rdfs:subClassOf, C2) :- t(C1, owl:allValuesFrom, Y1), t(C1, owl:onProperty, P), t(C2, owl:allValuesFrom, Y2), t(C2, owl:onProperty, P), t(Y1, rdfs:subClassOf, Y2).",
        ],
        "universal restrictions along subclasses",
    ),
    rule(
        "scm-avf2",
        Schema,
        &[
            "t(C2, rdfs:subClassOf, C1) :- t(C1, owl:allValuesFrom, Y), t(C1, owl:onProperty, P1), t(C2, owl:allValuesFrom, Y), t(C2, owl:onProperty, P2), t(P1, rdfs:subPropertyOf, P2).",
        ],
        "universal restrictions along subproperties",
    ),
    rule(
        "scm-int",
        Schema,
        &["t(C, rdfs:subClassOf, D) :- t(C, owl:intersectionOf, L), lmember(L, D)."],
        "an intersection is a subclass of its conjuncts",
    ),
    rule(
        "scm-uni",
        Schema,
        &["t(D, rdfs:subClassOf, C) :- t(C, owl:unionOf, L), lmember(L, D)."],
        "the disjuncts are subclasses of a union",
    ),
];

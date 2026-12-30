//! The entailment patterns of RDF 1.1 Semantics.

use super::RuleTable::*;
use super::{Rule, excluded, rule};

pub(super) const RDFS_RULES: &[Rule] = &[
    excluded(
        "rdfD1",
        Rdfs,
        "datatype entailment: it would add a blank node for every literal",
    ),
    rule(
        "rdfD2",
        Rdfs,
        &["t(P, rdf:type, rdf:Property) :- t(_, P, _)."],
        "every predicate is a property",
    ),
    excluded(
        "rdfs1",
        Rdfs,
        "datatype entailment: it types the IRIs of recognized datatypes",
    ),
    rule(
        "rdfs2",
        Rdfs,
        &["t(X, rdf:type, C) :- t(P, rdfs:domain, C), t(X, P, _)."],
        "domains",
    ),
    rule(
        "rdfs3",
        Rdfs,
        &["t(Y, rdf:type, C) :- t(P, rdfs:range, C), t(_, P, Y)."],
        "ranges",
    ),
    rule(
        "rdfs4a",
        Rdfs,
        &["t(X, rdf:type, rdfs:Resource) :- t(X, _, _)."],
        "subjects are resources",
    ),
    rule(
        "rdfs4b",
        Rdfs,
        &["t(Y, rdf:type, rdfs:Resource) :- t(_, _, Y)."],
        "objects are resources",
    ),
    rule(
        "rdfs5",
        Rdfs,
        &[
            "t(P, rdfs:subPropertyOf, R) :- t(P, rdfs:subPropertyOf, Q), t(Q, rdfs:subPropertyOf, R).",
        ],
        "rdfs:subPropertyOf is transitive",
    ),
    rule(
        "rdfs6",
        Rdfs,
        &["t(P, rdfs:subPropertyOf, P) :- t(P, rdf:type, rdf:Property)."],
        "rdfs:subPropertyOf is reflexive on properties",
    ),
    rule(
        "rdfs7",
        Rdfs,
        &["t(X, Q, Y) :- t(P, rdfs:subPropertyOf, Q), t(X, P, Y)."],
        "subproperties",
    ),
    rule(
        "rdfs8",
        Rdfs,
        &["t(C, rdfs:subClassOf, rdfs:Resource) :- t(C, rdf:type, rdfs:Class)."],
        "classes are subclasses of rdfs:Resource",
    ),
    rule(
        "rdfs9",
        Rdfs,
        &["t(X, rdf:type, D) :- t(C, rdfs:subClassOf, D), t(X, rdf:type, C)."],
        "subclass membership",
    ),
    rule(
        "rdfs10",
        Rdfs,
        &["t(C, rdfs:subClassOf, C) :- t(C, rdf:type, rdfs:Class)."],
        "rdfs:subClassOf is reflexive on classes",
    ),
    rule(
        "rdfs11",
        Rdfs,
        &["t(C, rdfs:subClassOf, E) :- t(C, rdfs:subClassOf, D), t(D, rdfs:subClassOf, E)."],
        "rdfs:subClassOf is transitive",
    ),
    rule(
        "rdfs12",
        Rdfs,
        &[
            "t(P, rdfs:subPropertyOf, rdfs:member) :- t(P, rdf:type, rdfs:ContainerMembershipProperty).",
        ],
        "container membership properties",
    ),
    rule(
        "rdfs13",
        Rdfs,
        &["t(D, rdfs:subClassOf, rdfs:Literal) :- t(D, rdf:type, rdfs:Datatype)."],
        "datatypes are subclasses of rdfs:Literal",
    ),
    excluded(
        "axiomatic triples",
        Rdfs,
        "the RDF and RDFS axiomatic triples (infinitely many: rdf:_1, rdf:_2, ...) are not added, \
         as in OWL 2 RL/RDF",
    ),
];

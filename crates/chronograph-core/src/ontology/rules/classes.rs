//! The rules about the classes themselves: a fresh instance of each named class decides subsumption and
//! satisfiability.

use super::RuleTable::*;
use super::{Rule, rule};

/// The test that `C` is an IRI: not a blank node, a literal or a triple term.
pub(super) const NAMED: &str =
    "!starts_with(C, \"_:\"), !starts_with(C, \"\\\"\"), !starts_with(C, \"<<(\")";

/// The named classes of the RDFS profile.
const RDFS_CLASSES: &[&str] = &[
    "class(C) :- t(C, rdf:type, rdfs:Class), NAMED.",
    "class(C) :- t(C, rdfs:subClassOf, _), NAMED.",
    "class(C) :- t(_, rdfs:subClassOf, C), NAMED.",
];

/// The class-level rules of the RDFS profile: `ptype(C, D)` holds when a fresh instance of the
/// named class `C` is an instance of `D`, which is `C ⊑ D`.
pub(super) const RDFS_CLASS_RULES: &[Rule] = &[
    rule(
        "class:classes",
        ClassLevel,
        RDFS_CLASSES,
        "named classes: IRIs typed rdfs:Class or used with rdfs:subClassOf",
    ),
    rule(
        "class:self",
        ClassLevel,
        &["ptype(C, C) :- class(C)."],
        "the fresh instance of C is a member of C",
    ),
    rule(
        "class:rdfs9",
        ClassLevel,
        &["ptype(C, E) :- ptype(C, D), t(D, rdfs:subClassOf, E)."],
        "rdfs9 for the fresh instance",
    ),
];

/// The named classes of the OWL 2 RL profile.
const OWL_CLASSES: &[&str] = &[
    "class(C) :- t(C, rdf:type, owl:Class), NAMED.",
    "class(C) :- t(C, rdf:type, rdfs:Class), NAMED.",
    "class(C) :- t(C, rdfs:subClassOf, _), NAMED.",
    "class(C) :- t(_, rdfs:subClassOf, C), NAMED.",
    "class(C) :- t(C, owl:equivalentClass, _), NAMED.",
    "class(C) :- t(_, owl:equivalentClass, C), NAMED.",
    "class(C) :- t(C, owl:disjointWith, _), NAMED.",
    "class(C) :- t(_, owl:disjointWith, C), NAMED.",
];

/// The class-level rules of the OWL 2 RL profile: the rules of tables 5–7 that type an
/// instance, applied to a fresh instance of each named class `C` (`ptype(C, D)`: it is a
/// member of `D`; `pval(C, P, Y)`: it has the value `Y` for `P`), and the rules that derive
/// `false` for it (`unsat(C)`). How the fresh instances would interact with other individuals
/// (owl:sameAs, the types of the individuals they point to) is not followed, so these rules
/// are sound for subsumption and unsatisfiability but not complete.
pub(super) const OWL_CLASS_RULES: &[Rule] = &[
    rule(
        "class:classes",
        ClassLevel,
        OWL_CLASSES,
        "named classes: IRIs typed owl:Class or rdfs:Class, or used with rdfs:subClassOf, \
         owl:equivalentClass or owl:disjointWith",
    ),
    rule(
        "class:self",
        ClassLevel,
        &["ptype(C, C) :- class(C)."],
        "the fresh instance of C is a member of C",
    ),
    rule(
        "class:cax-sco",
        ClassLevel,
        &["ptype(C, E) :- ptype(C, D), t(D, rdfs:subClassOf, E)."],
        "cax-sco for the fresh instance",
    ),
    rule(
        "class:cax-eqc1",
        ClassLevel,
        &["ptype(C, E) :- ptype(C, D), t(D, owl:equivalentClass, E)."],
        "cax-eqc1 for the fresh instance",
    ),
    rule(
        "class:cax-eqc2",
        ClassLevel,
        &["ptype(C, E) :- ptype(C, D), t(E, owl:equivalentClass, D)."],
        "cax-eqc2 for the fresh instance",
    ),
    rule(
        "class:cls-int1",
        ClassLevel,
        &[
            "pall(C, K) :- inthead(L), lcell(L, K), t(K, rdf:first, D), t(K, rdf:rest, rdf:nil), ptype(C, D).",
            "pall(C, K) :- inthead(L), lcell(L, K), t(K, rdf:first, D), t(K, rdf:rest, E), pall(C, E), ptype(C, D).",
            "ptype(C, I) :- t(I, owl:intersectionOf, L), pall(C, L).",
        ],
        "cls-int1 for the fresh instance",
    ),
    rule(
        "class:cls-int2",
        ClassLevel,
        &["ptype(C, D) :- ptype(C, I), t(I, owl:intersectionOf, L), lmember(L, D)."],
        "cls-int2 for the fresh instance",
    ),
    rule(
        "class:cls-uni",
        ClassLevel,
        &["ptype(C, U) :- ptype(C, D), t(U, owl:unionOf, L), lmember(L, D)."],
        "cls-uni for the fresh instance",
    ),
    rule(
        "class:cls-hv1",
        ClassLevel,
        &["pval(C, P, Y) :- ptype(C, R), t(R, owl:hasValue, Y), t(R, owl:onProperty, P)."],
        "cls-hv1 for the fresh instance",
    ),
    rule(
        "class:prp-spo1",
        ClassLevel,
        &["pval(C, Q, Y) :- pval(C, P, Y), t(P, rdfs:subPropertyOf, Q)."],
        "prp-spo1 for the fresh instance",
    ),
    rule(
        "class:prp-eqp1",
        ClassLevel,
        &["pval(C, Q, Y) :- pval(C, P, Y), t(P, owl:equivalentProperty, Q)."],
        "prp-eqp1 for the fresh instance",
    ),
    rule(
        "class:prp-eqp2",
        ClassLevel,
        &["pval(C, Q, Y) :- pval(C, P, Y), t(Q, owl:equivalentProperty, P)."],
        "prp-eqp2 for the fresh instance",
    ),
    rule(
        "class:prp-dom",
        ClassLevel,
        &["ptype(C, D) :- pval(C, P, _), t(P, rdfs:domain, D)."],
        "prp-dom for the fresh instance",
    ),
    rule(
        "class:cls-hv2",
        ClassLevel,
        &["ptype(C, R) :- pval(C, P, Y), t(R, owl:hasValue, Y), t(R, owl:onProperty, P)."],
        "cls-hv2 for the fresh instance",
    ),
    rule(
        "class:cls-svf1",
        ClassLevel,
        &[
            "ptype(C, R) :- pval(C, P, Y), t(R, owl:someValuesFrom, D), t(R, owl:onProperty, P), t(Y, rdf:type, D).",
        ],
        "cls-svf1 for the fresh instance",
    ),
    rule(
        "class:cls-svf2",
        ClassLevel,
        &[
            "ptype(C, R) :- pval(C, P, _), t(R, owl:someValuesFrom, owl:Thing), t(R, owl:onProperty, P).",
        ],
        "cls-svf2 for the fresh instance",
    ),
    rule(
        "class:cls-nothing2",
        ClassLevel,
        &["unsat(C) :- ptype(C, owl:Nothing)."],
        "unsatisfiable: a subclass of owl:Nothing",
    ),
    rule(
        "class:cax-dw",
        ClassLevel,
        &["unsat(C) :- ptype(C, A), t(A, owl:disjointWith, B), ptype(C, B)."],
        "unsatisfiable: a subclass of two disjoint classes",
    ),
    rule(
        "class:cax-adc",
        ClassLevel,
        &[
            "unsat(C) :- t(X, rdf:type, owl:AllDisjointClasses), t(X, owl:members, L), lpair(L, A, B), ptype(C, A), ptype(C, B).",
        ],
        "unsatisfiable: a subclass of two members of owl:AllDisjointClasses",
    ),
    rule(
        "class:cls-com",
        ClassLevel,
        &["unsat(C) :- ptype(C, A), t(A, owl:complementOf, B), ptype(C, B)."],
        "unsatisfiable: a subclass of a class and its complement",
    ),
    rule(
        "class:cls-maxc1",
        ClassLevel,
        &[concat!(
            "unsat(C) :- ptype(C, R), t(R, owl:maxCardinality, N), literal(N, ",
            zero!(),
            "), t(R, owl:onProperty, P), pval(C, P, _)."
        )],
        "unsatisfiable: a value for a property with maximum cardinality 0",
    ),
    rule(
        "class:cls-maxqc1",
        ClassLevel,
        &[concat!(
            "unsat(C) :- ptype(C, R), t(R, owl:maxQualifiedCardinality, N), literal(N, ",
            zero!(),
            "), t(R, owl:onProperty, P), t(R, owl:onClass, D), pval(C, P, Y), t(Y, rdf:type, D)."
        )],
        "unsatisfiable: a value of a class with maximum qualified cardinality 0",
    ),
    rule(
        "class:cls-maxqc2",
        ClassLevel,
        &[concat!(
            "unsat(C) :- ptype(C, R), t(R, owl:maxQualifiedCardinality, N), literal(N, ",
            zero!(),
            "), t(R, owl:onProperty, P), t(R, owl:onClass, owl:Thing), pval(C, P, _)."
        )],
        "unsatisfiable: a value with maximum qualified cardinality 0 on owl:Thing",
    ),
    rule(
        "class:prp-pdw",
        ClassLevel,
        &["unsat(C) :- pval(C, P1, Y), t(P1, owl:propertyDisjointWith, P2), pval(C, P2, Y)."],
        "unsatisfiable: one value for two disjoint properties",
    ),
];

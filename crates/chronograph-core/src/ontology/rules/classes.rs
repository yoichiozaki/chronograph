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
///
/// [`OWL_VALUE_RULES`] do the same for the values that existential restrictions require.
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

/// The class-level rules about existential restrictions, `some(R, P, D)`: `R` is `P some D`. A
/// member `x` of `R` has a value `w` in `D`, and what holds for every such pair `(x, w)` types both:
///
/// * `psub(P, Q)`: every pair of `P` is a pair of `Q`; `pinv(P, Q)`: turned round, it is one of `Q`.
///   Only properties of restrictions are followed;
/// * `vtype(P, D, E)`: `w` is a member of `E`; `vnone(P, D)`: there can be no `w`;
/// * `rtype(R, E)`: `x` is a member of `E`; `rnone(R)`: there can be no `x`.
///
/// The arguments are nodes of the graph, so nothing new is created. These conclusions are no
/// triples: the closure stays that of OWL 2 RL. They come after all other rules, so that what those
/// derive is explained as it was.
pub(in crate::ontology) const OWL_VALUE_RULES: &[Rule] = &[
    rule(
        "class:properties",
        ClassLevel,
        &[
            "psub(P, P) :- t(R, owl:someValuesFrom, _), t(R, owl:onProperty, P).",
            "psub(P, P) :- t(R, owl:hasValue, _), t(R, owl:onProperty, P).",
        ],
        "the properties of restrictions with a value",
    ),
    rule(
        "class:scm-spo",
        ClassLevel,
        &[
            "psub(P, R) :- psub(P, Q), t(Q, rdfs:subPropertyOf, R).",
            "pinv(P, R) :- pinv(P, Q), t(Q, rdfs:subPropertyOf, R).",
        ],
        "scm-spo for them and for their inverses",
    ),
    rule(
        "class:prp-inv1",
        ClassLevel,
        &[
            "pinv(P, R) :- psub(P, Q), t(Q, owl:inverseOf, R).",
            "psub(P, R) :- pinv(P, Q), t(Q, owl:inverseOf, R).",
        ],
        "prp-inv1 for the pairs of these properties",
    ),
    rule(
        "class:prp-inv2",
        ClassLevel,
        &[
            "pinv(P, R) :- psub(P, Q), t(R, owl:inverseOf, Q).",
            "psub(P, R) :- pinv(P, Q), t(R, owl:inverseOf, Q).",
        ],
        "prp-inv2 for the pairs of these properties",
    ),
    rule(
        "class:prp-symp",
        ClassLevel,
        &[
            "pinv(P, Q) :- psub(P, Q), t(Q, rdf:type, owl:SymmetricProperty).",
            "psub(P, Q) :- pinv(P, Q), t(Q, rdf:type, owl:SymmetricProperty).",
        ],
        "prp-symp for the pairs of these properties",
    ),
    rule(
        "class:prp-inv",
        ClassLevel,
        &["pval(C, Q, Y) :- pval(C, P, Y), psub(P, Q)."],
        "a value of the fresh instance along two inverses",
    ),
    rule(
        "class:prp-rng",
        ClassLevel,
        &["ptype(C, E) :- pval(C, P, _), pinv(P, Q), t(Q, rdfs:range, E)."],
        "prp-rng of an inverse for the fresh instance",
    ),
    rule(
        "class:value",
        ClassLevel,
        &[
            "some(R, P, D) :- t(R, owl:someValuesFrom, D), t(R, owl:onProperty, P).",
            "vtype(P, D, D) :- some(_, P, D).",
        ],
        "the value that P some D requires is a member of D",
    ),
    rule(
        "class:value-cax-sco",
        ClassLevel,
        &["vtype(P, D, F) :- vtype(P, D, E), t(E, rdfs:subClassOf, F)."],
        "cax-sco for the required value",
    ),
    rule(
        "class:value-prp-rng",
        ClassLevel,
        &["vtype(P, D, E) :- some(_, P, D), psub(P, Q), t(Q, rdfs:range, E)."],
        "prp-rng for the required value",
    ),
    rule(
        "class:value-prp-dom",
        ClassLevel,
        &["vtype(P, D, E) :- some(_, P, D), pinv(P, Q), t(Q, rdfs:domain, E)."],
        "prp-dom of an inverse for the required value",
    ),
    rule(
        "class:value-cls-svf2",
        ClassLevel,
        &["vtype(P, D, S) :- some(_, P, D), pinv(P, Q), some(S, Q, owl:Thing)."],
        "cls-svf2 of an inverse for the required value",
    ),
    rule(
        "class:value-some",
        ClassLevel,
        &["vtype(P, D, E) :- vtype(P, D, R), rtype(R, E)."],
        "a required value that is a member of P some D itself",
    ),
    rule(
        "class:some-prp-dom",
        ClassLevel,
        &["rtype(R, E) :- some(R, P, _), psub(P, Q), t(Q, rdfs:domain, E)."],
        "prp-dom for the members of P some D",
    ),
    rule(
        "class:some-prp-rng",
        ClassLevel,
        &["rtype(R, E) :- some(R, P, _), pinv(P, Q), t(Q, rdfs:range, E)."],
        "prp-rng of an inverse for the members of P some D",
    ),
    rule(
        "class:some-cls-svf1",
        ClassLevel,
        &["rtype(R, S) :- some(R, P, D), vtype(P, D, E), psub(P, Q), some(S, Q, E)."],
        "cls-svf1 for the members of P some D",
    ),
    rule(
        "class:some-cls-svf2",
        ClassLevel,
        &["rtype(R, S) :- some(R, P, _), psub(P, Q), some(S, Q, owl:Thing)."],
        "cls-svf2 for the members of P some D",
    ),
    rule(
        "class:some",
        ClassLevel,
        &["ptype(C, E) :- ptype(C, R), rtype(R, E)."],
        "a fresh instance that is a member of P some D",
    ),
    rule(
        "class:value-cls-nothing2",
        ClassLevel,
        &["vnone(P, D) :- vtype(P, D, owl:Nothing)."],
        "no value: a member of owl:Nothing",
    ),
    rule(
        "class:value-cax-dw",
        ClassLevel,
        &["vnone(P, D) :- vtype(P, D, A), t(A, owl:disjointWith, B), vtype(P, D, B)."],
        "no value: a member of two disjoint classes",
    ),
    rule(
        "class:value-cax-adc",
        ClassLevel,
        &[
            "vnone(P, D) :- t(X, rdf:type, owl:AllDisjointClasses), t(X, owl:members, L), lpair(L, A, B), vtype(P, D, A), vtype(P, D, B).",
        ],
        "no value: a member of two members of owl:AllDisjointClasses",
    ),
    rule(
        "class:value-cls-com",
        ClassLevel,
        &["vnone(P, D) :- vtype(P, D, A), t(A, owl:complementOf, B), vtype(P, D, B)."],
        "no value: a member of a class and its complement",
    ),
    rule(
        "class:value-unsat",
        ClassLevel,
        &[
            "vnone(P, D) :- vtype(P, D, E), unsat(E).",
            "vnone(P, D) :- vtype(P, D, R), rnone(R).",
        ],
        "no value: a member of an unsatisfiable class or restriction",
    ),
    rule(
        "class:some-unsat",
        ClassLevel,
        &[
            "rnone(R) :- some(R, P, D), vnone(P, D).",
            "unsat(C) :- ptype(C, R), rnone(R).",
        ],
        "unsatisfiable: a subclass of P some D that can have no value",
    ),
];

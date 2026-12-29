//! The rule sets of the reasoner as Datalog programs: RDFS entailment (RDF 1.1 Semantics) and
//! the OWL 2 RL/RDF rules (OWL 2 Profiles §4.3, tables 4–9), plus the class-level rules that
//! decide subsumption and satisfiability with a fresh instance per class.
//!
//! Every triple, asserted or entailed, is a fact `t(S, P, O)` (a generalized triple: literals
//! may be subjects inside the reasoning; only RDF triples are reported). The asserted triples
//! are the facts of `triple/3`, those of the graphs the reasoner reads. Each rule of the
//! specifications is one or more clauses; [`program`] concatenates them and remembers which rule
//! each clause implements, so that explanations name the rules of the specifications.
//!
//! The datatype rules of table 8 speak about all literals and all pairs of them. The program holds
//! what they entail about the literals of the graph, without the triples that only say something
//! about a literal as a subject and that no other rule reads: such triples are no RDF and never
//! reported, and there would be one for every pair of literals. Where an ontology gives such a rule
//! something to read, the triples are derived.

use super::Profile;

/// Where a rule comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum RuleTable {
    /// RDF 1.1 Semantics: the RDF and RDFS entailment patterns (rdfD1, rdfD2, rdfs1–rdfs13).
    Rdfs,
    /// OWL 2 Profiles table 4: the semantics of equality.
    Equality,
    /// Table 5: the semantics of axioms about properties.
    Properties,
    /// Table 6: the semantics of classes.
    Classes,
    /// Table 7: the semantics of class axioms.
    ClassAxioms,
    /// Table 8: the semantics of datatypes.
    Datatypes,
    /// Table 9: the semantics of schema vocabulary.
    Schema,
    /// Chronograph's class-level rules: instance rules applied to a fresh instance of each named
    /// class, for subsumption and satisfiability.
    ClassLevel,
}

impl RuleTable {
    /// A short description: `"RDF 1.1 Semantics"`, `"OWL 2 RL table 4"`, ..., `"class level"`.
    pub fn as_str(self) -> &'static str {
        match self {
            RuleTable::Rdfs => "RDF 1.1 Semantics",
            RuleTable::Equality => "OWL 2 RL table 4",
            RuleTable::Properties => "OWL 2 RL table 5",
            RuleTable::Classes => "OWL 2 RL table 6",
            RuleTable::ClassAxioms => "OWL 2 RL table 7",
            RuleTable::Datatypes => "OWL 2 RL table 8",
            RuleTable::Schema => "OWL 2 RL table 9",
            RuleTable::ClassLevel => "class level",
        }
    }
}

/// One rule of a profile and how the reasoner handles it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RuleInfo {
    /// The rule's name in its specification (`"cax-sco"`, `"rdfs9"`), or `class:` and the name
    /// of the instance rule it applies, for the class-level rules.
    pub name: &'static str,
    /// Where the rule comes from.
    pub table: RuleTable,
    /// Whether the reasoner implements it.
    pub covered: bool,
    /// What the rule does, or why it is excluded.
    pub note: &'static str,
}

struct Rule {
    name: &'static str,
    table: RuleTable,
    clauses: &'static [&'static str],
    note: &'static str,
}

const fn rule(
    name: &'static str,
    table: RuleTable,
    clauses: &'static [&'static str],
    note: &'static str,
) -> Rule {
    Rule {
        name,
        table,
        clauses,
        note,
    }
}

const fn excluded(name: &'static str, table: RuleTable, why: &'static str) -> Rule {
    rule(name, table, &[], why)
}

use RuleTable::*;

/// The name of the clause that reads the snapshot's triples.
pub(crate) const ASSERTED: &str = "asserted";
/// The name of the list helper clauses.
pub(crate) const LIST: &str = "list";
/// The name of the clauses about single literals, which hold whatever the graph says.
pub(crate) const LITERAL: &str = "literal";

/// The triples of the graphs that the reasoner reads (see `Datalog::build_on`).
const ASSERT: Rule = rule(
    ASSERTED,
    Rdfs,
    &["t(S, P, O) :- triple(S, P, O)."],
    "the triples of the graphs read",
);

const RDFS_RULES: &[Rule] = &[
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

/// List support shared by the OWL 2 RL rules, `LIST[h, e1, ..., en]` of table 3:
///
/// * `lhead(L)`: `L` is the head of a list some construct uses;
/// * `lcell(L, C)`: `C` is reached from `L` through cells that have an `rdf:first`;
/// * `lend(C)`: `C` reaches `rdf:nil` through cells that have an `rdf:first`;
/// * `lmember(L, X)`: `X` is an element of a list `LIST[L, ...]`;
/// * `lpair(L, A, B)`: `A` comes before `B` in a list from `L` (positions `i < j`).
const LISTS: Rule = rule(
    LIST,
    Equality,
    &[
        "lhead(L) :- t(_, owl:intersectionOf, L).",
        "lhead(L) :- t(_, owl:unionOf, L).",
        "lhead(L) :- t(_, owl:oneOf, L).",
        "lhead(L) :- t(_, owl:members, L).",
        "lhead(L) :- t(_, owl:distinctMembers, L).",
        "lhead(L) :- t(_, owl:propertyChainAxiom, L).",
        "lhead(L) :- t(_, owl:hasKey, L).",
        "lcell(L, L) :- lhead(L).",
        "lcell(L, D) :- lcell(L, C), t(C, rdf:first, _), t(C, rdf:rest, D).",
        "lend(C) :- t(C, rdf:first, _), t(C, rdf:rest, rdf:nil).",
        "lend(C) :- t(C, rdf:first, _), t(C, rdf:rest, D), lend(D).",
        "lmember(L, X) :- lcell(L, C), lend(C), t(C, rdf:first, X).",
        "pairhead(L) :- t(_, owl:members, L).",
        "pairhead(L) :- t(_, owl:distinctMembers, L).",
        "lafter(C, D) :- pairhead(L), lcell(L, C), t(C, rdf:first, _), t(C, rdf:rest, D).",
        "lafter(C, E) :- lafter(C, D), t(D, rdf:first, _), t(D, rdf:rest, E).",
        "lpair(L, A, B) :- pairhead(L), lcell(L, C), lafter(C, D), lend(D), t(C, rdf:first, A), t(D, rdf:first, B).",
    ],
    "list cells, members and ordered pairs of members (table 3)",
);

/// What the datatype rules need to know about the literals of the graph (see
/// [`datatypes`](super::datatypes)):
///
/// * `literal(X, V)`: the data value of the literal `X`, named by its canonical literal `V`;
/// * `illtyped(X, D)`: the lexical form of `X` is none of its datatype `D`, so it has no value.
const LITERALS: Rule = rule(
    LITERAL,
    Datatypes,
    &[
        "literal(X, V) :- triple(_, _, X), V = data_value(X).",
        "illtyped(X, D) :- triple(_, _, X), D = ill_typed(X).",
    ],
    "the literals of the graphs read and their data values",
);

/// The number 0 as `literal/2` names it, as a Datalog string.
macro_rules! zero {
    () => {
        "\"\\\"0\\\"^^<http://www.w3.org/2001/XMLSchema#decimal>\""
    };
}

/// The number 1 as `literal/2` names it, as a Datalog string.
macro_rules! one {
    () => {
        "\"\\\"1\\\"^^<http://www.w3.org/2001/XMLSchema#decimal>\""
    };
}

const OWL_RULES: &[Rule] = &[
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
         axiom uses owl:differentFrom; eq-diff1, prp-irp and prp-pdw compare the values)",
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

/// The test that `C` is an IRI: not a blank node, a literal or a triple term.
const NAMED: &str = "!starts_with(C, \"_:\"), !starts_with(C, \"\\\"\"), !starts_with(C, \"<<(\")";

/// The named classes of the RDFS profile.
const RDFS_CLASSES: &[&str] = &[
    "class(C) :- t(C, rdf:type, rdfs:Class), NAMED.",
    "class(C) :- t(C, rdfs:subClassOf, _), NAMED.",
    "class(C) :- t(_, rdfs:subClassOf, C), NAMED.",
];

/// The class-level rules of the RDFS profile: `ptype(C, D)` holds when a fresh instance of the
/// named class `C` is an instance of `D`, which is `C ⊑ D`.
const RDFS_CLASS_RULES: &[Rule] = &[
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
const OWL_CLASS_RULES: &[Rule] = &[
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

fn rules(profile: Profile) -> Vec<&'static Rule> {
    let mut out: Vec<&'static Rule> = vec![&ASSERT];
    match profile {
        Profile::Rdfs => {
            out.extend(RDFS_RULES);
            out.extend(RDFS_CLASS_RULES);
        }
        Profile::OwlRl => {
            out.push(&LISTS);
            out.push(&LITERALS);
            out.extend(OWL_RULES);
            out.extend(OWL_CLASS_RULES);
        }
    }
    out
}

/// The rules of a profile in the order of their specification, with their coverage. The
/// clause that reads the snapshot and the helpers for lists and literals are not listed; the
/// class-level rules come last.
pub fn rule_table(profile: Profile) -> Vec<RuleInfo> {
    rules(profile)
        .into_iter()
        .filter(|r| ![ASSERTED, LIST, LITERAL].contains(&r.name))
        .map(|r| RuleInfo {
            name: r.name,
            table: r.table,
            covered: !r.clauses.is_empty(),
            note: r.note,
        })
        .collect()
}

/// A rule set as a program: its text and the rule of every clause, by clause number.
pub(crate) struct ProgramText {
    pub(crate) text: String,
    pub(crate) clause_rules: Vec<&'static str>,
}

/// Whether a rule of a profile, or one of their helpers, has this name.
pub(crate) fn is_rule_name(name: &str) -> bool {
    let mut all = [Profile::Rdfs, Profile::OwlRl].into_iter().flat_map(rules);
    all.any(|r| r.name == name)
}

/// The Datalog program of a profile. `own`: whether other rules follow, which can derive triples
/// with literals that no graph holds. Then the literals are those of the entailed triples.
pub(crate) fn program(profile: Profile, own: bool) -> ProgramText {
    let mut text = String::new();
    let mut clause_rules = Vec::new();
    for r in rules(profile) {
        for c in r.clauses {
            let mut c = c.replace("NAMED", NAMED);
            if own {
                c = c.replace("triple(_, _, X)", "t(_, _, X)");
            }
            text.push_str(&c);
            text.push('\n');
            clause_rules.push(r.name);
        }
    }
    ProgramText { text, clause_rules }
}

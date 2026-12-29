//! What the rules read of lists and literals.

use super::RuleTable::*;
use super::{LIST, LITERAL, Rule, rule};

/// List support shared by the OWL 2 RL rules, `LIST[h, e1, ..., en]` of table 3:
///
/// * `lhead(L)`: `L` is the head of a list some construct uses;
/// * `lcell(L, C)`: `C` is reached from `L` through cells that have an `rdf:first`;
/// * `lend(C)`: `C` reaches `rdf:nil` through cells that have an `rdf:first`;
/// * `lmember(L, X)`: `X` is an element of a list `LIST[L, ...]`;
/// * `lpair(L, A, B)`: `A` comes before `B` in a list from `L` (positions `i < j`).
pub(super) const LISTS: Rule = rule(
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
pub(super) const LITERALS: Rule = rule(
    LITERAL,
    Datatypes,
    &[
        "literal(X, V) :- triple(_, _, X), V = data_value(X).",
        "illtyped(X, D) :- triple(_, _, X), D = ill_typed(X).",
    ],
    "the literals of the graphs read and their data values",
);

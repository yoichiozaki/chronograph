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

mod classes;
mod lists;
mod owl;
mod rdfs;

use super::Profile;
pub(super) use classes::OWL_VALUE_RULES;
use classes::{NAMED, OWL_CLASS_RULES, RDFS_CLASS_RULES};
use lists::{LISTS, LITERALS};
use owl::OWL_RULES;
use rdfs::RDFS_RULES;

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

pub(super) struct Rule {
    pub(super) name: &'static str,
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
            out.extend(OWL_VALUE_RULES);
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
            text.push_str(&c.replace("NAMED", NAMED));
            text.push('\n');
            clause_rules.push(r.name);
        }
    }
    if own {
        text = text.replace("triple(_, _, X)", "t(_, _, X)");
    }
    ProgramText { text, clause_rules }
}

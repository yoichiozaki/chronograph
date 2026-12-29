//! Ontology toolkit: RDFS and OWL 2 RL reasoning over RDF snapshots, ontology alignment,
//! coherence repair and integration with provenance (`docs/ontology.md` has the tutorial, the
//! rule coverage and the guarantees).
//!
//! * [`Reasoner`] materializes the RDFS or OWL 2 RL/RDF entailments of a snapshot that holds
//!   RDF (see [`crate::rdf`]) with the [Datalog engine](mod@crate::datalog), follows versions
//!   incrementally with [`Reasoner::at`], explains every entailment, and decides subsumption
//!   and satisfiability of named classes with a fresh instance per class. [`rule_table`] lists
//!   the rules of each [`Profile`] with their coverage.
//! * [`align`] matches the classes and properties of two ontologies (lexical and structural
//!   matchers, deterministic one-to-one selection); [`evaluate`] scores an alignment against a
//!   reference, and [`generate_pair`] makes seeded ontology pairs with reference alignments.
//! * [`repair`] removes the correspondences that make classes unsatisfiable, greedily or with
//!   the smallest loss of confidence, and explains every removal.
//! * [`integrate`] merges two ontologies through an alignment on a branch, with each
//!   correspondence's confidence, matcher and provenance as edge attributes (RDF 1.2
//!   annotations when serialized), a taxonomy view and a report.
//!
//! ```
//! use chronograph_core::ontology::{Profile, Reasoner};
//! use chronograph_core::rdf::{self, Format, ParseOptions};
//!
//! let s = rdf::parse(
//!     "PREFIX : <http://ex/>
//!      PREFIX owl: <http://www.w3.org/2002/07/owl#>
//!      PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
//!      :Cat rdfs:subClassOf :Mammal . :Mammal rdfs:subClassOf :Animal .
//!      :tom a :Cat .",
//!     Format::Turtle,
//!     &ParseOptions::default(),
//!     "v1",
//! )?;
//! let r = Reasoner::build(&s, Profile::OwlRl)?;
//! assert!(r.is_subclass("http://ex/Cat", "http://ex/Animal"));
//! let rdf_type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
//! assert!(r.contains("http://ex/tom", rdf_type, "http://ex/Animal"));
//! let steps = r.explain("http://ex/tom", rdf_type, "http://ex/Animal")?.unwrap();
//! assert_eq!(steps[0].rule.as_deref(), Some("cax-sco"));
//! # Ok::<(), chronograph_core::Error>(())
//! ```

mod align;
pub(crate) mod datatypes;
mod generate;
mod integrate;
mod reasoner;
mod repair;
mod rules;

pub use align::{
    AlignOptions, Correspondence, EntityKind, Evaluation, Relation, Vocabulary, align, align_on,
    evaluate, isub, normalize,
};
pub use generate::{NAMESPACE_A, NAMESPACE_B, PairOptions, SyntheticPair, generate_pair};
pub use integrate::{
    IntegrateOptions, Integration, IntegrationReport, PROVENANCE_ATTRIBUTES, integrate,
};
pub(crate) use reasoner::is_rdf;
pub use reasoner::{
    EntailmentChanges, EntailmentCounts, Entailments, Explanation, ExplanationKind,
    ExplanationStep, INFERRED_ATTRIBUTE, Inconsistency, Reasoner, history,
};
pub use repair::{Conflict, Removal, Repair, RepairMethod, RepairOptions, repair, repair_on};
pub use rules::{RuleInfo, RuleTable, rule_table};

/// The `rdf:type` IRI.
pub const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
/// The `rdfs:subClassOf` IRI.
pub const RDFS_SUBCLASS_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
/// The `rdfs:label` IRI.
pub const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
/// The OWL namespace.
pub const OWL: &str = "http://www.w3.org/2002/07/owl#";
/// The `owl:equivalentClass` IRI.
pub const OWL_EQUIVALENT_CLASS: &str = "http://www.w3.org/2002/07/owl#equivalentClass";
/// The `owl:equivalentProperty` IRI.
pub const OWL_EQUIVALENT_PROPERTY: &str = "http://www.w3.org/2002/07/owl#equivalentProperty";
/// The `owl:Nothing` IRI.
pub const OWL_NOTHING: &str = "http://www.w3.org/2002/07/owl#Nothing";
/// The `owl:Thing` IRI.
pub const OWL_THING: &str = "http://www.w3.org/2002/07/owl#Thing";
/// The SKOS namespace.
pub const SKOS: &str = "http://www.w3.org/2004/02/skos/core#";

/// A rule set: which entailments the [`Reasoner`] computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Profile {
    /// RDFS entailment (RDF 1.1 Semantics): rdfD2 and rdfs2–rdfs13, without datatype
    /// entailment and axiomatic triples.
    Rdfs,
    /// The OWL 2 RL/RDF rules (OWL 2 Profiles §4.3, tables 4–9), the datatype rules of table 8 on
    /// the value space of [`xsd`](crate::rdf::xsd).
    OwlRl,
}

impl Profile {
    /// `"rdfs"` or `"owl-rl"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Rdfs => "rdfs",
            Profile::OwlRl => "owl-rl",
        }
    }

    /// The profile named `"rdfs"` or `"owl-rl"` (also `"owl2-rl"` and `"owlrl"`;
    /// case-insensitive).
    pub fn from_name(name: &str) -> Option<Profile> {
        match name.to_ascii_lowercase().as_str() {
            "rdfs" => Some(Profile::Rdfs),
            "owl-rl" | "owl2-rl" | "owlrl" | "owl_rl" => Some(Profile::OwlRl),
            _ => None,
        }
    }
}

/// Whether a node ID is an IRI: not a blank node (`_:`), a literal (`"`) or a triple term
/// (`<<(`).
pub(crate) fn is_iri(id: &str) -> bool {
    !(id.starts_with("_:") || id.starts_with('"') || id.starts_with("<<("))
}

#[cfg(test)]
mod tests;

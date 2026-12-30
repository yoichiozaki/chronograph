//! Names of RDFS and OWL, and those of RDF that only its neighbours need. [`crate::ontology`] exports
//! some of them.

/// The RDFS namespace.
pub(crate) const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
pub(crate) const RDFS_CLASS: &str = "http://www.w3.org/2000/01/rdf-schema#Class";
/// The `rdfs:subClassOf` IRI.
pub const RDFS_SUBCLASS_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
pub(crate) const RDFS_SUBPROPERTY_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subPropertyOf";
pub(crate) const RDFS_DOMAIN: &str = "http://www.w3.org/2000/01/rdf-schema#domain";
pub(crate) const RDFS_RANGE: &str = "http://www.w3.org/2000/01/rdf-schema#range";
/// The `rdfs:label` IRI.
pub const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
pub(crate) const RDFS_LITERAL: &str = "http://www.w3.org/2000/01/rdf-schema#Literal";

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
pub(crate) const OWL_IMPORTS: &str = "http://www.w3.org/2002/07/owl#imports";

pub(crate) const RDF_PLAIN_LITERAL: &str =
    "http://www.w3.org/1999/02/22-rdf-syntax-ns#PlainLiteral";

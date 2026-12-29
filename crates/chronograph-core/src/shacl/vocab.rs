//! The SHACL vocabulary and the RDF terms that shapes graphs use.

macro_rules! sh {
    ($($name:ident = $local:literal;)*) => {
        $(pub(crate) const $name: &str = concat!("http://www.w3.org/ns/shacl#", $local);)*
    };
}

sh! {
    NODE_SHAPE = "NodeShape";
    PROPERTY_SHAPE = "PropertyShape";
    TARGET_NODE = "targetNode";
    TARGET_CLASS = "targetClass";
    TARGET_SUBJECTS_OF = "targetSubjectsOf";
    TARGET_OBJECTS_OF = "targetObjectsOf";
    PATH = "path";
    INVERSE_PATH = "inversePath";
    ALTERNATIVE_PATH = "alternativePath";
    ZERO_OR_MORE_PATH = "zeroOrMorePath";
    ONE_OR_MORE_PATH = "oneOrMorePath";
    ZERO_OR_ONE_PATH = "zeroOrOnePath";
    CLASS = "class";
    DATATYPE = "datatype";
    NODE_KIND = "nodeKind";
    MIN_COUNT = "minCount";
    MAX_COUNT = "maxCount";
    MIN_EXCLUSIVE = "minExclusive";
    MIN_INCLUSIVE = "minInclusive";
    MAX_EXCLUSIVE = "maxExclusive";
    MAX_INCLUSIVE = "maxInclusive";
    MIN_LENGTH = "minLength";
    MAX_LENGTH = "maxLength";
    PATTERN = "pattern";
    FLAGS = "flags";
    LANGUAGE_IN = "languageIn";
    UNIQUE_LANG = "uniqueLang";
    EQUALS = "equals";
    DISJOINT = "disjoint";
    LESS_THAN = "lessThan";
    LESS_THAN_OR_EQUALS = "lessThanOrEquals";
    NOT = "not";
    AND = "and";
    OR = "or";
    XONE = "xone";
    NODE = "node";
    PROPERTY = "property";
    QUALIFIED_VALUE_SHAPE = "qualifiedValueShape";
    QUALIFIED_MIN_COUNT = "qualifiedMinCount";
    QUALIFIED_MAX_COUNT = "qualifiedMaxCount";
    QUALIFIED_VALUE_SHAPES_DISJOINT = "qualifiedValueShapesDisjoint";
    CLOSED = "closed";
    IGNORED_PROPERTIES = "ignoredProperties";
    HAS_VALUE = "hasValue";
    IN = "in";
    DEACTIVATED = "deactivated";
    SEVERITY = "severity";
    MESSAGE = "message";
    ENTAILMENT = "entailment";
    VIOLATION = "Violation";
    IRI = "IRI";
    BLANK_NODE = "BlankNode";
    LITERAL = "Literal";
    BLANK_NODE_OR_IRI = "BlankNodeOrIRI";
    BLANK_NODE_OR_LITERAL = "BlankNodeOrLiteral";
    IRI_OR_LITERAL = "IRIOrLiteral";
    SPARQL = "sparql";
    SELECT = "select";
    ASK = "ask";
    PREFIXES = "prefixes";
    DECLARE = "declare";
    PREFIX = "prefix";
    NAMESPACE = "namespace";
    CONSTRAINT_COMPONENT = "ConstraintComponent";
    PARAMETER = "parameter";
    OPTIONAL = "optional";
    LABEL_TEMPLATE = "labelTemplate";
    VALIDATOR = "validator";
    NODE_VALIDATOR = "nodeValidator";
    PROPERTY_VALIDATOR = "propertyValidator";
    SELECT_VALIDATOR = "SPARQLSelectValidator";
    ASK_VALIDATOR = "SPARQLAskValidator";
    JS_VALIDATOR = "JSValidator";
    VALIDATION_REPORT = "ValidationReport";
    VALIDATION_RESULT = "ValidationResult";
    CONFORMS = "conforms";
    SHAPES_GRAPH_WELL_FORMED = "shapesGraphWellFormed";
    DETAIL = "detail";
    RESULT = "result";
    FOCUS_NODE = "focusNode";
    RESULT_PATH = "resultPath";
    VALUE = "value";
    SOURCE_SHAPE = "sourceShape";
    SOURCE_CONSTRAINT = "sourceConstraint";
    SOURCE_CONSTRAINT_COMPONENT = "sourceConstraintComponent";
    RESULT_SEVERITY = "resultSeverity";
    RESULT_MESSAGE = "resultMessage";
    CLASS_COMPONENT = "ClassConstraintComponent";
    DATATYPE_COMPONENT = "DatatypeConstraintComponent";
    NODE_KIND_COMPONENT = "NodeKindConstraintComponent";
    MIN_COUNT_COMPONENT = "MinCountConstraintComponent";
    MAX_COUNT_COMPONENT = "MaxCountConstraintComponent";
    MIN_EXCLUSIVE_COMPONENT = "MinExclusiveConstraintComponent";
    MIN_INCLUSIVE_COMPONENT = "MinInclusiveConstraintComponent";
    MAX_EXCLUSIVE_COMPONENT = "MaxExclusiveConstraintComponent";
    MAX_INCLUSIVE_COMPONENT = "MaxInclusiveConstraintComponent";
    MIN_LENGTH_COMPONENT = "MinLengthConstraintComponent";
    MAX_LENGTH_COMPONENT = "MaxLengthConstraintComponent";
    PATTERN_COMPONENT = "PatternConstraintComponent";
    LANGUAGE_IN_COMPONENT = "LanguageInConstraintComponent";
    UNIQUE_LANG_COMPONENT = "UniqueLangConstraintComponent";
    EQUALS_COMPONENT = "EqualsConstraintComponent";
    DISJOINT_COMPONENT = "DisjointConstraintComponent";
    LESS_THAN_COMPONENT = "LessThanConstraintComponent";
    LESS_THAN_OR_EQUALS_COMPONENT = "LessThanOrEqualsConstraintComponent";
    NOT_COMPONENT = "NotConstraintComponent";
    AND_COMPONENT = "AndConstraintComponent";
    OR_COMPONENT = "OrConstraintComponent";
    XONE_COMPONENT = "XoneConstraintComponent";
    NODE_COMPONENT = "NodeConstraintComponent";
    QUALIFIED_MIN_COUNT_COMPONENT = "QualifiedMinCountConstraintComponent";
    QUALIFIED_MAX_COUNT_COMPONENT = "QualifiedMaxCountConstraintComponent";
    CLOSED_COMPONENT = "ClosedConstraintComponent";
    HAS_VALUE_COMPONENT = "HasValueConstraintComponent";
    IN_COMPONENT = "InConstraintComponent";
    SPARQL_COMPONENT = "SPARQLConstraintComponent";
}

/// The RDF terms `true` and `false`.
pub(crate) const TRUE: &str = "\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>";
pub(crate) const FALSE: &str = "\"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>";

pub(crate) const RDFS_CLASS: &str = "http://www.w3.org/2000/01/rdf-schema#Class";
pub(crate) const RDFS_SUB_CLASS_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
pub(crate) const OWL_IMPORTS: &str = "http://www.w3.org/2002/07/owl#imports";
/// The entailment regime that a reasoner gives, whatever its profile.
pub(crate) const RDFS_ENTAILMENT: &str = "http://www.w3.org/ns/entailment/RDFS";

/// The parameters of the constraint components of SHACL Core and `sh:sparql`: a node that has a
/// value for one of them is a shape.
pub(crate) const PARAMETERS: &[&str] = &[
    CLASS,
    DATATYPE,
    NODE_KIND,
    MIN_COUNT,
    MAX_COUNT,
    MIN_EXCLUSIVE,
    MIN_INCLUSIVE,
    MAX_EXCLUSIVE,
    MAX_INCLUSIVE,
    MIN_LENGTH,
    MAX_LENGTH,
    PATTERN,
    FLAGS,
    LANGUAGE_IN,
    UNIQUE_LANG,
    EQUALS,
    DISJOINT,
    LESS_THAN,
    LESS_THAN_OR_EQUALS,
    NOT,
    AND,
    OR,
    XONE,
    NODE,
    PROPERTY,
    QUALIFIED_VALUE_SHAPE,
    QUALIFIED_MIN_COUNT,
    QUALIFIED_MAX_COUNT,
    QUALIFIED_VALUE_SHAPES_DISJOINT,
    CLOSED,
    IGNORED_PROPERTIES,
    HAS_VALUE,
    IN,
    SPARQL,
];

/// The properties of which a shape has at most one value (the `-maxCount` rules of Appendix B of
/// the Recommendation, and `multiple-parameters` for the parameters of a component that has
/// several). Each value of the others declares a constraint of its own.
pub(crate) const SINGLE_VALUED: &[&str] = &[
    PATH,
    SEVERITY,
    DEACTIVATED,
    DATATYPE,
    NODE_KIND,
    MIN_COUNT,
    MAX_COUNT,
    MIN_EXCLUSIVE,
    MIN_INCLUSIVE,
    MAX_EXCLUSIVE,
    MAX_INCLUSIVE,
    MIN_LENGTH,
    MAX_LENGTH,
    PATTERN,
    FLAGS,
    LANGUAGE_IN,
    UNIQUE_LANG,
    QUALIFIED_VALUE_SHAPE,
    QUALIFIED_MIN_COUNT,
    QUALIFIED_MAX_COUNT,
    QUALIFIED_VALUE_SHAPES_DISJOINT,
    CLOSED,
    IGNORED_PROPERTIES,
    IN,
];

/// The parameters that a node shape cannot have (the `-scope` rules of Appendix B).
pub(crate) const PROPERTY_SHAPES_ONLY: &[&str] = &[
    MIN_COUNT,
    MAX_COUNT,
    UNIQUE_LANG,
    LESS_THAN,
    LESS_THAN_OR_EQUALS,
    QUALIFIED_VALUE_SHAPE,
];

/// The target predicates.
pub(crate) const TARGETS: &[&str] = &[
    TARGET_NODE,
    TARGET_CLASS,
    TARGET_SUBJECTS_OF,
    TARGET_OBJECTS_OF,
];

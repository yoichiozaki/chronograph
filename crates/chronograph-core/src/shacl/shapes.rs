//! Compiles a shapes graph: which nodes are shapes, their targets, paths and constraints, and
//! the access automaton that tells which focus nodes a change of the data graph can affect.

mod constraints;
mod queries;
mod recursion;
mod triples;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use super::hazards::Hazards;
use super::path::{self, Automaton, Path, Step, read_list};
use super::sparql::{self, Component, SparqlConstraint};
use super::vocab::*;
use crate::error::{Error, Result};
use crate::rdf::blank::{Labels, add_labels};
use crate::rdf::xsd;
use crate::rdf::{RDF_DIR_LANG_STRING, RDF_LANG_STRING, RDF_TYPE, TermRef};
use crate::regex::Regex;
use queries::check_parameters;
use recursion::{Ordered, find_failures, in_order};
pub(crate) use triples::Triples;

/// Index of a compiled shape.
pub(crate) type ShapeId = u32;

/// The focus nodes a shape declares.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Targets {
    pub(crate) nodes: Vec<Arc<str>>,
    pub(crate) classes: Vec<Arc<str>>,
    pub(crate) subjects_of: Vec<Arc<str>>,
    pub(crate) objects_of: Vec<Arc<str>>,
}

impl Targets {
    pub(crate) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
            && self.classes.is_empty()
            && self.subjects_of.is_empty()
            && self.objects_of.is_empty()
    }
}

/// A bound of a value range constraint: the literal and its value (`None` if it has none).
#[derive(Clone, Debug)]
pub(crate) struct Bound {
    literal: Arc<str>,
    pub(crate) value: Option<xsd::Value>,
}

/// The literal decides: a value may be NaN, which equals nothing.
impl PartialEq for Bound {
    fn eq(&self, other: &Self) -> bool {
        self.literal == other.literal
    }
}

/// Node kinds as bits: IRI 1, blank node 2, literal 4.
pub(crate) const KIND_IRI: u8 = 1;
pub(crate) const KIND_BLANK: u8 = 2;
pub(crate) const KIND_LITERAL: u8 = 4;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Constraint {
    Class(Arc<str>),
    Datatype(Arc<str>),
    NodeKind(u8),
    MinCount(u64),
    MaxCount(u64),
    MinExclusive(Bound),
    MinInclusive(Bound),
    MaxExclusive(Bound),
    MaxInclusive(Bound),
    MinLength(u64),
    MaxLength(u64),
    Pattern(Arc<Regex>),
    LanguageIn(Vec<String>),
    UniqueLang,
    Equals(Arc<str>),
    Disjoint(Arc<str>),
    LessThan(Arc<str>),
    LessThanOrEquals(Arc<str>),
    Not(ShapeId),
    And(Vec<ShapeId>),
    Or(Vec<ShapeId>),
    Xone(Vec<ShapeId>),
    Node(ShapeId),
    Property(ShapeId),
    QualifiedMin {
        shape: ShapeId,
        count: u64,
        siblings: Vec<ShapeId>,
    },
    QualifiedMax {
        shape: ShapeId,
        count: u64,
        siblings: Vec<ShapeId>,
    },
    Closed(BTreeSet<Arc<str>>),
    HasValue(Arc<str>),
    In(BTreeSet<Arc<str>>),
    Sparql(Arc<SparqlConstraint>),
}

impl Constraint {
    /// The shapes that it refers to.
    fn references(&self) -> impl Iterator<Item = ShapeId> + '_ {
        let (one, more): (_, &[ShapeId]) = match self {
            Constraint::Not(t) | Constraint::Node(t) | Constraint::Property(t) => (Some(*t), &[]),
            Constraint::And(ts) | Constraint::Or(ts) | Constraint::Xone(ts) => (None, ts),
            Constraint::QualifiedMin {
                shape, siblings, ..
            }
            | Constraint::QualifiedMax {
                shape, siblings, ..
            } => (Some(*shape), siblings),
            _ => (None, &[]),
        };
        one.into_iter().chain(more.iter().copied())
    }
}

/// A compiled shape.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Shape {
    pub(crate) node: Arc<str>,
    pub(crate) path: Option<Arc<Path>>,
    pub(crate) targets: Targets,
    pub(crate) deactivated: bool,
    pub(crate) severity: Arc<str>,
    pub(crate) messages: Arc<[Arc<str>]>,
    pub(crate) constraints: Vec<Constraint>,
    /// The state of the access automaton at the focus node.
    pub(crate) entry: u32,
    /// The state at the focus node from which transitions follow the path alone, and not the
    /// queries as well.
    pub(crate) start: u32,
    /// The state at the value nodes (`entry` for node shapes).
    pub(crate) value: u32,
    /// The cycle of shapes that refer to each other and to themselves, if it is on one.
    pub(crate) cycle: Option<u32>,
    /// Whether a query checks it or a shape that it leads to. Any query can fail, by its `?failure` or
    /// by what it reads.
    pub(crate) can_fail: bool,
}

/// What evaluating a shape reads at a node in a state of the access automaton, besides the
/// transitions leaving the state.
#[derive(Clone, Debug, Default)]
pub(crate) struct Reads {
    /// The `rdf:type` objects (`sh:class`).
    pub(crate) types: bool,
    /// Every triple of the node as subject (`sh:closed`, queries).
    pub(crate) all_out: bool,
    /// Every triple of the node as object (queries).
    pub(crate) all_in: bool,
    /// The objects with these predicates (property pair constraints).
    pub(crate) out: Vec<Arc<str>>,
    /// Triples of other nodes (queries).
    pub(crate) anywhere: Vec<Pattern>,
}

/// The subject, predicate and object of the triples that a query reads wherever they are (`None`:
/// any).
pub(crate) type Pattern = [Option<Arc<str>>; 3];

#[derive(Clone, PartialEq)]
pub(crate) struct GraphTriples {
    pub(crate) name: Arc<str>,
    pub(crate) triples: Arc<[[Arc<str>; 3]]>,
}

/// A compiled shapes graph.
pub(crate) struct Compiled {
    pub(crate) graph: Option<GraphTriples>,
    pub(crate) shapes: Vec<Shape>,
    /// Shapes with targets that are not deactivated, sorted by node ID.
    pub(crate) roots: Vec<ShapeId>,
    /// Transitions follow paths from focus nodes to value nodes and empty transitions lead from
    /// value nodes to the shapes they are checked against.
    pub(crate) access: Automaton,
    /// Reads per state of `access`.
    pub(crate) reads: Vec<Reads>,
    /// Classes whose SHACL instances matter: class targets and `sh:class` values.
    pub(crate) classes: Vec<Arc<str>>,
    /// Whether some shape reads triples of every predicate (closed shapes and some queries).
    pub(crate) closed: bool,
    /// Predicates the shapes read (paths, property pairs, targets, queries, and `rdf:type` and
    /// `rdfs:subClassOf` when classes matter).
    pub(crate) predicates: BTreeSet<Arc<str>>,
    /// What can make the queries fail, if there are any.
    pub(crate) hazards: Option<Hazards>,
    /// The entailment regimes that the shapes graph requires (`sh:entailment`), sorted.
    pub(crate) entailments: BTreeSet<Arc<str>>,
}

impl Compiled {
    /// Whether a validation reads triples with the predicate `p`.
    pub(crate) fn reads_predicate(&self, p: &str) -> bool {
        self.closed || self.predicates.contains(p)
    }

    /// The labels of the blank nodes in the terms that nodes of the data are compared with. (Other
    /// constraints compare with IRIs and literals.)
    pub(crate) fn compared(&self) -> Labels {
        let mut labels = Labels::new();
        if let Some(graph) = &self.graph {
            for [s, _, o] in graph.triples.iter() {
                add_labels(s, &mut labels);
                add_labels(o, &mut labels);
            }
        }
        for constraint in self.shapes.iter().flat_map(|s| &s.constraints) {
            match constraint {
                Constraint::HasValue(t) => add_labels(t, &mut labels),
                Constraint::In(list) => list.iter().for_each(|t| add_labels(t, &mut labels)),
                Constraint::Sparql(c) => c.terms().for_each(|t| add_labels(t, &mut labels)),
                _ => {}
            }
        }
        labels
    }
}

fn invalid(node: &str, why: impl std::fmt::Display) -> Error {
    Error::InvalidArgument(format!(
        "the shapes graph is not well-formed: shape {node}: {why}"
    ))
}

/// The lexical form and the datatype of a literal.
pub(crate) fn literal_parts(id: &str) -> Option<(String, String)> {
    match TermRef::parse(id).ok()? {
        TermRef::Literal(l) => Some((l.lexical.into_owned(), l.datatype.to_string())),
        _ => None,
    }
}

pub(crate) fn is_resource(id: &str) -> bool {
    !id.starts_with('"') && !id.starts_with("<<(")
}

/// Whether a term can be a message: a string or a language-tagged string.
pub(crate) fn text(id: &str) -> bool {
    let types = [xsd::STRING, RDF_LANG_STRING, RDF_DIR_LANG_STRING];
    literal_parts(id).is_some_and(|(_, datatype)| types.contains(&&*datatype))
}

fn iri(node: &str, param: &str, value: &Arc<str>) -> Result<Arc<str>> {
    if value.starts_with("_:") || !is_resource(value) {
        return Err(invalid(
            node,
            format!("the value {value} of <{param}> is not an IRI"),
        ));
    }
    Ok(value.clone())
}

/// The SHACL instances of `sh:NodeShape` and of `sh:PropertyShape`.
struct Kinds {
    node_shapes: BTreeSet<Arc<str>>,
    property_shapes: BTreeSet<Arc<str>>,
}

struct Compiler<'g> {
    g: &'g Triples,
    kinds: &'g Kinds,
    components: &'g [Component],
    /// Whether the shapes are only checked. Then the parameters of deactivated shapes count as
    /// well, and references are not followed, so that nothing else of the result has a meaning.
    checking: bool,
    shapes: Vec<Shape>,
    ids: HashMap<Arc<str>, ShapeId>,
    /// [`Shape::entry`] of every shape, also of those that are not compiled yet.
    entries: Vec<u32>,
    access: Automaton,
    reads: Vec<Reads>,
    classes: BTreeSet<Arc<str>>,
    closed: bool,
}

impl<'g> Compiler<'g> {
    /// Compiles `nodes`, which are [`in_order`], or only checks them.
    fn run(
        g: &'g Triples,
        kinds: &'g Kinds,
        components: &'g [Component],
        nodes: &[Ordered],
        checking: bool,
    ) -> Result<Self> {
        let mut c = Compiler {
            g,
            kinds,
            components,
            checking,
            shapes: Vec::with_capacity(nodes.len()),
            ids: HashMap::with_capacity(nodes.len()),
            entries: Vec::with_capacity(nodes.len()),
            access: Automaton::default(),
            reads: Vec::new(),
            classes: BTreeSet::new(),
            closed: false,
        };
        for (id, shape) in nodes.iter().enumerate() {
            c.ids.insert(shape.node.clone(), id as ShapeId);
            let entry = c.state();
            c.entries.push(entry);
        }
        for shape in nodes {
            let shape = c.compile(shape)?;
            c.shapes.push(shape);
        }
        if !checking {
            find_failures(&mut c.shapes);
        }
        Ok(c)
    }

    fn state(&mut self) -> u32 {
        self.access.state()
    }

    /// The reads of state `q` (path construction adds states of its own).
    fn reads_at(&mut self, q: u32) -> &mut Reads {
        self.reads.resize(
            self.access.out.len().max(self.reads.len()),
            Reads::default(),
        );
        &mut self.reads[q as usize]
    }

    fn one(&self, node: &str, param: &str) -> Result<Option<Arc<str>>> {
        let values = self.g.objects(node, param);
        match values.len() {
            0 => Ok(None),
            1 => Ok(values.into_iter().next()),
            _ => Err(invalid(
                node,
                format!("it has several values for <{param}>"),
            )),
        }
    }

    /// Checks that `node` is either a node shape or a property shape, with no more values than
    /// allowed and only parameters of its kind.
    fn check_kind(&self, node: &Arc<str>) -> Result<()> {
        for p in SINGLE_VALUED {
            self.one(node, p)?;
        }
        if !self.g.objects(node, PATH).is_empty() {
            if self.kinds.node_shapes.contains(node) {
                return Err(invalid(node, "it is a sh:NodeShape, but it has an sh:path"));
            }
            return Ok(());
        }
        if self.kinds.property_shapes.contains(node) {
            return Err(invalid(
                node,
                "it is a sh:PropertyShape, but it has no sh:path",
            ));
        }
        for p in PROPERTY_SHAPES_ONLY {
            if !self.g.objects(node, p).is_empty() {
                return Err(invalid(
                    node,
                    format!("only property shapes have <{p}>, and it has no sh:path"),
                ));
            }
        }
        Ok(())
    }

    /// Compiles the next shape.
    fn compile(&mut self, shape: &Ordered) -> Result<Shape> {
        let Ordered {
            node,
            siblings,
            cycle,
        } = shape;
        let g = self.g;
        self.check_kind(node)?;
        let deactivated = match self.one(node, DEACTIVATED)? {
            None => false,
            Some(v) if &*v == TRUE => true,
            Some(v) if &*v == FALSE => false,
            Some(v) => {
                return Err(invalid(
                    node,
                    format!("its sh:deactivated {v} is neither true nor false"),
                ));
            }
        };
        let severity = match self.one(node, SEVERITY)? {
            Some(v) => iri(node, SEVERITY, &v)?,
            None => Arc::from(VIOLATION),
        };
        let mut messages = Vec::new();
        for m in g.objects(node, MESSAGE) {
            if !text(&m) {
                return Err(invalid(
                    node,
                    format!("its sh:message {m} is neither a string nor a language-tagged string"),
                ));
            }
            messages.push(m);
        }
        let path = match self.one(node, PATH)? {
            Some(p) => Some(Arc::new(path::parse(g, &p).map_err(|e| invalid(node, e))?)),
            None => None,
        };
        let targets = targets(g, node)?;
        // Every node conforms to a deactivated shape, which reads nothing, but its parameters are
        // checked.
        let used = !deactivated || self.checking;
        let entry = self.entries[self.shapes.len()];
        let (mut start, mut value) = (entry, entry);
        if let Some(p) = path.as_ref().filter(|_| used) {
            if self.has_queries(node) {
                start = self.state();
                self.access.edge(entry, Step::Eps, start);
            }
            value = self.state();
            self.access.path(p, false, start, value);
        }
        let mut shape = Shape {
            node: node.clone(),
            path,
            targets,
            deactivated,
            severity,
            messages: messages.into(),
            constraints: Vec::new(),
            entry,
            start,
            value,
            cycle: *cycle,
            can_fail: false,
        };
        if used {
            shape.constraints = self.constraints(node, siblings, entry, value)?;
            self.queries(&mut shape)?;
        }
        Ok(shape)
    }
}

fn targets(g: &Triples, node: &Arc<str>) -> Result<Targets> {
    let mut t = Targets {
        nodes: g.objects(node, TARGET_NODE),
        ..Targets::default()
    };
    if let Some(v) = t
        .nodes
        .iter()
        .find(|v| v.starts_with("_:") || v.starts_with("<<("))
    {
        return Err(invalid(
            node,
            format!("its sh:targetNode {v} is neither an IRI nor a literal"),
        ));
    }
    for (param, list) in [
        (TARGET_CLASS, &mut t.classes),
        (TARGET_SUBJECTS_OF, &mut t.subjects_of),
        (TARGET_OBJECTS_OF, &mut t.objects_of),
    ] {
        for v in g.objects(node, param) {
            list.push(iri(node, param, &v)?);
        }
    }
    Ok(t)
}

/// The nodes that are shapes (section 2.1 of the Recommendation). A literal that some shape
/// refers to is left out: it is an error of that shape.
fn shape_nodes(g: &Triples) -> Result<BTreeSet<Arc<str>>> {
    let mut out: BTreeSet<Arc<str>> = BTreeSet::new();
    out.extend(g.instances(NODE_SHAPE));
    out.extend(g.instances(PROPERTY_SHAPE));
    for p in TARGETS.iter().chain(PARAMETERS) {
        out.extend(g.with_predicate(p).iter().map(|(s, _)| s.clone()));
    }
    for p in [NODE, PROPERTY, NOT, QUALIFIED_VALUE_SHAPE] {
        out.extend(g.with_predicate(p).iter().map(|(_, o)| o.clone()));
    }
    for p in [AND, OR, XONE] {
        let mut wrong = Vec::new();
        for (s, list) in g.with_predicate(p) {
            match read_list(g, list) {
                Ok(members) => out.extend(members),
                Err(e) => wrong.push((s, list, e)),
            }
        }
        // The one that is reported does not depend on the names of blank nodes.
        wrong.sort_by(|(a, b, _), (c, d, _)| g.compare(a, c).then_with(|| g.compare(b, d)));
        if let Some((s, _, e)) = wrong.into_iter().next() {
            return Err(invalid(s, e));
        }
    }
    out.retain(|node| is_resource(node));
    Ok(out)
}

fn kinds(g: &Triples) -> Kinds {
    Kinds {
        node_shapes: g.instances(NODE_SHAPE),
        property_shapes: g.instances(PROPERTY_SHAPE),
    }
}

/// Implicit class targets: classes that are declared as shapes (section 2.1.3.3). What is a shape
/// for another reason, such as a parameter, has no such target.
fn implicit_targets(g: &Triples, kinds: &Kinds) -> BTreeSet<Arc<str>> {
    let mut implicit = g.instances(RDFS_CLASS);
    implicit.retain(|c| kinds.node_shapes.contains(c) || kinds.property_shapes.contains(c));
    implicit
}

/// Checks the shapes graph `g` and compiles the shapes that targets lead to.
pub(crate) fn compile(g: &Triples) -> Result<Compiled> {
    let kinds = kinds(g);
    let shapes = shape_nodes(g)?;
    let implicit = implicit_targets(g, &kinds);
    if let Some(node) = implicit.iter().find(|node| node.starts_with("_:")) {
        return Err(invalid(
            node,
            "it is also a class, whose instances it targets, so it must be an IRI",
        ));
    }
    // Every shape is checked, also a definition that no target leads to (yet).
    let components = sparql::components(g)?;
    Compiler::run(g, &kinds, &components, &in_order(g, &shapes)?, true)?;
    check_parameters(g, &kinds, &components, &shapes)?;
    // Only what the targets lead to is compiled for validation: the rest must not add to the
    // predicates and classes whose changes matter.
    let mut targeted = implicit.clone();
    for p in TARGETS {
        targeted.extend(g.with_predicate(p).iter().map(|(s, _)| s.clone()));
    }
    assemble(g, &kinds, &components, &implicit, &targeted)
}

/// Compiles every shape of `g`, which [`compile`] has checked.
pub(crate) fn compile_all(g: &Triples) -> Result<Compiled> {
    let kinds = kinds(g);
    let implicit = implicit_targets(g, &kinds);
    let components = sparql::components(g)?;
    assemble(g, &kinds, &components, &implicit, &shape_nodes(g)?)
}

/// Compiles the shapes `nodes` and those that they lead to.
fn assemble(
    g: &Triples,
    kinds: &Kinds,
    components: &[Component],
    implicit: &BTreeSet<Arc<str>>,
    nodes: &BTreeSet<Arc<str>>,
) -> Result<Compiled> {
    let mut c = Compiler::run(g, kinds, components, &in_order(g, nodes)?, false)?;
    let mut roots = Vec::new();
    for node in nodes {
        let id = c.ids[node];
        let shape = &mut c.shapes[id as usize];
        if implicit.contains(node) {
            shape.targets.classes.push(node.clone());
        }
        if !shape.deactivated && !shape.targets.is_empty() {
            roots.push(id);
            c.classes.extend(shape.targets.classes.iter().cloned());
        }
    }
    let mut predicates: BTreeSet<Arc<str>> = BTreeSet::new();
    let states = c.access.out.len();
    c.reads.resize(states, Reads::default());
    for transitions in &c.access.out {
        for (step, _) in transitions {
            if let Step::Fwd(p) | Step::Inv(p) = step {
                predicates.insert(p.clone());
            }
        }
    }
    for r in &c.reads {
        predicates.extend(r.out.iter().cloned());
        predicates.extend(r.anywhere.iter().filter_map(|[_, p, _]| p.clone()));
    }
    for &r in &roots {
        let t = &c.shapes[r as usize].targets;
        predicates.extend(t.subjects_of.iter().cloned());
        predicates.extend(t.objects_of.iter().cloned());
    }
    if !c.classes.is_empty() {
        predicates.insert(Arc::from(RDF_TYPE));
        predicates.insert(Arc::from(RDFS_SUB_CLASS_OF));
    }
    let mut hazards = None;
    for constraint in c.shapes.iter().flat_map(|s| &s.constraints) {
        if let Constraint::Sparql(c) = constraint {
            c.add_hazards(hazards.get_or_insert_with(Hazards::new));
        }
    }
    Ok(Compiled {
        graph: g.for_queries(&c.shapes),
        shapes: c.shapes,
        roots,
        access: c.access,
        reads: c.reads,
        classes: c.classes.into_iter().collect(),
        closed: c.closed,
        predicates,
        hazards,
        entailments: (g.with_predicate(ENTAILMENT).iter())
            .map(|(_, regime)| regime.clone())
            .collect(),
    })
}

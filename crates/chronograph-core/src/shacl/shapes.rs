//! Compiles a shapes graph: which nodes are shapes, their targets, paths and constraints, and
//! the access automaton that tells which focus nodes a change of the data graph can affect.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::data::{Asserted, Data};
use super::eval::Eval;
use super::hazards::Hazards;
use super::path::{self, Automaton, Path, Step, read_list};
use super::sparql::{self, Component, SparqlConstraint};
use super::vocab::*;
use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};
use crate::rdf::blank::{Labels, Shared, add_labels};
use crate::rdf::dataset::{quad_has_blank, stable_labels};
use crate::rdf::xsd;
use crate::rdf::{
    Graphs, Iri, Quad, RDF_DIR_LANG_STRING, RDF_LANG_STRING, RDF_TYPE, Term, TermRef,
};
use crate::regex::Regex;
use crate::sparql::prebound;

/// Pairs of node IDs by node ID: `(predicate, object)` by subject, `(predicate, subject)` by
/// object, `(subject, object)` by predicate.
type Pairs = HashMap<Arc<str>, Vec<(Arc<str>, Arc<str>)>>;

/// The triples of the shapes graph, indexed both ways. Terms come in the order of their node IDs, and the
/// blank nodes of shapes in the order of `stable`, so that no order depends on how they are called.
#[derive(Default)]
pub(crate) struct Triples {
    out: Pairs,
    inc: Pairs,
    by_predicate: Pairs,
    /// Labels for the blank nodes of shapes that follow from what the graph says about them.
    stable: HashMap<Arc<str>, Arc<str>>,
}

impl Triples {
    pub(crate) fn new(triples: impl IntoIterator<Item = (Arc<str>, Arc<str>, Arc<str>)>) -> Self {
        let mut t = Triples::default();
        for (s, p, o) in triples {
            t.out
                .entry(s.clone())
                .or_default()
                .push((p.clone(), o.clone()));
            t.inc
                .entry(o.clone())
                .or_default()
                .push((p.clone(), s.clone()));
            t.by_predicate.entry(p).or_default().push((s, o));
        }
        for v in t.lists() {
            v.sort();
            v.dedup();
        }
        let stable = t.stable_labels();
        if !stable.is_empty() {
            for v in t.lists() {
                v.sort_by(|(a, b), (c, d)| {
                    place(a, &stable)
                        .cmp(&place(c, &stable))
                        .then_with(|| place(b, &stable).cmp(&place(d, &stable)))
                });
            }
            t.stable = stable;
        }
        t
    }

    fn lists(&mut self) -> impl Iterator<Item = &mut Vec<(Arc<str>, Arc<str>)>> {
        let both = self.out.values_mut().chain(self.inc.values_mut());
        both.chain(self.by_predicate.values_mut())
    }

    /// Stable labels for the blank nodes that the shapes lead to (those of other data can be many), as
    /// [`stable_labels`] gives them to a document. None if they are too much alike to be told apart in a
    /// reasonable time.
    fn stable_labels(&self) -> HashMap<Arc<str>, Arc<str>> {
        let of_shapes =
            |triples: &&Vec<(Arc<str>, _)>| triples.iter().any(|(p, _)| p.starts_with(super::SH));
        let described = self.out.iter().filter(|(_, triples)| of_shapes(triples));
        let mut queue: Vec<&Arc<str>> = described.map(|(s, _)| s).collect();
        let mut seen: HashSet<&Arc<str>> = HashSet::new();
        let mut quads: Vec<Quad> = Vec::new();
        while let Some(s) = queue.pop() {
            if !seen.insert(s) {
                continue;
            }
            for (p, o) in self.triples_of(s) {
                cancel::poll();
                if o.starts_with("_:") {
                    queue.push(o);
                }
                let terms = (Term::from_node_id(s), Iri::new(p), Term::from_node_id(o));
                if let (Ok(s), Ok(p), Ok(o)) = terms
                    && let Ok(quad) = Quad::new(s, p, o, None)
                    && quad_has_blank(&quad)
                {
                    quads.push(quad);
                }
            }
        }
        cancel::sort(&mut quads);
        stable_labels(&quads.iter().collect::<Vec<_>>(), None).unwrap_or_default()
    }

    /// These terms in order.
    fn sorted(&self, terms: BTreeSet<Arc<str>>) -> Vec<Arc<str>> {
        let mut out: Vec<Arc<str>> = terms.into_iter().collect();
        out.sort_by(|a, b| place(a, &self.stable).cmp(&place(b, &self.stable)));
        out
    }

    /// The triples with subject `s` as `(predicate, object)`, sorted.
    pub(crate) fn triples_of(&self, s: &str) -> &[(Arc<str>, Arc<str>)] {
        self.out.get(s).map_or(&[], Vec::as_slice)
    }

    /// The objects of `(s, p, ?)`, sorted.
    pub(crate) fn objects(&self, s: &str, p: &str) -> Vec<Arc<str>> {
        self.triples_of(s)
            .iter()
            .filter(|(q, _)| &**q == p)
            .map(|(_, o)| o.clone())
            .collect()
    }

    /// The subjects of `(?, p, o)`, sorted.
    pub(crate) fn subjects(&self, p: &str, o: &str) -> Vec<Arc<str>> {
        self.inc.get(o).map_or_else(Vec::new, |v| {
            v.iter()
                .filter(|(q, _)| &**q == p)
                .map(|(_, s)| s.clone())
                .collect()
        })
    }

    /// Every `(s, o)` with predicate `p`, sorted.
    pub(crate) fn with_predicate(&self, p: &str) -> &[(Arc<str>, Arc<str>)] {
        self.by_predicate.get(p).map_or(&[], Vec::as_slice)
    }

    /// The triples as a graph of their own.
    fn snapshot(&self) -> Result<Snapshot> {
        let mut g = Graph::new_multi(true);
        let none = std::iter::empty::<(&str, crate::Value)>;
        for (s, triples) in &self.out {
            for (p, o) in triples {
                for node in [s, o] {
                    if !g.has_node(node) {
                        g.add_node(node)?;
                    }
                }
                g.add_parallel_edge(s, o, Some(p), 1, none())?;
            }
        }
        Ok(g.commit(""))
    }

    /// The SHACL instances of `class` (`rdf:type/rdfs:subClassOf*`).
    pub(crate) fn instances(&self, class: &str) -> BTreeSet<Arc<str>> {
        let mut classes: HashSet<Arc<str>> = HashSet::new();
        let mut queue: VecDeque<Arc<str>> = VecDeque::from([Arc::from(class)]);
        while let Some(c) = queue.pop_front() {
            if classes.insert(c.clone()) {
                queue.extend(self.subjects(RDFS_SUB_CLASS_OF, &c));
            }
        }
        classes
            .iter()
            .flat_map(|c| self.subjects(RDF_TYPE, c))
            .collect()
    }
}

/// Where a term is in the order of [`Triples`].
fn place<'a>(
    id: &'a str,
    stable: &'a HashMap<Arc<str>, Arc<str>>,
) -> (&'a str, Option<&'a Arc<str>>, &'a str) {
    match id.strip_prefix("_:") {
        Some(label) => ("_:", stable.get(label), label),
        None => (id, None, ""),
    }
}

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

/// A compiled shapes graph.
pub(crate) struct Compiled {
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

/// A non-negative `xsd:integer` parameter (values beyond `u64` saturate: no count reaches them).
fn count(node: &str, param: &str, value: &str) -> Result<u64> {
    let bad = || {
        invalid(
            node,
            format!("the value {value} of <{param}> is not a non-negative integer (xsd:integer)"),
        )
    };
    let (lexical, datatype) = literal_parts(value).ok_or_else(bad)?;
    match xsd::parse(&lexical, &datatype) {
        Some(Ok(xsd::Value::Integer(d))) if !d.is_negative() && datatype == xsd::INTEGER => {
            Ok(d.canonical().parse::<u64>().unwrap_or(u64::MAX))
        }
        _ => Err(bad()),
    }
}

/// A boolean parameter: SHACL activates `sh:uniqueLang`, `sh:closed` and
/// `sh:qualifiedValueShapesDisjoint` only with the term `true`, so `"1"^^xsd:boolean` is
/// false (W3C test uniqueLang-002); a value that is no boolean is an error.
fn boolean(node: &str, param: &str, value: &str) -> Result<bool> {
    let bad = || {
        invalid(
            node,
            format!("the value {value} of <{param}> is not a boolean"),
        )
    };
    let (lexical, datatype) = literal_parts(value).ok_or_else(bad)?;
    match xsd::parse(&lexical, &datatype) {
        Some(Ok(xsd::Value::Boolean(_))) => Ok(lexical == "true"),
        _ => Err(bad()),
    }
}

fn string(node: &str, param: &str, value: &str) -> Result<String> {
    match literal_parts(value) {
        Some((lexical, datatype)) if datatype == xsd::STRING => Ok(lexical),
        _ => Err(invalid(
            node,
            format!("the value {value} of <{param}> is not a string"),
        )),
    }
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

/// Deepest nesting of shapes that refer to each other.
const MAX_LEVELS: usize = 256;

/// A shape that another one refers to.
struct Reference {
    shape: Arc<str>,
    parameter: &'static str,
    /// Whether a node can fail the other shape because it conforms to this one.
    negative: bool,
}

/// The shapes that validating `node` leads to: those its parameters refer to and, for
/// `sh:qualifiedValueShapesDisjoint`, their siblings. A deactivated shape leads to none, because
/// every node conforms to it. (Values that are no shapes are left to [`Compiler::refer`].)
fn references(g: &Triples, node: &Arc<str>) -> Result<Vec<Reference>> {
    if g.objects(node, DEACTIVATED).iter().any(|v| &**v == TRUE) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut add = |shapes: Vec<Arc<str>>, parameter: &'static str, negative: bool| {
        let shapes = shapes.into_iter().filter(|s| is_resource(s));
        out.extend(shapes.map(|shape| Reference {
            shape,
            parameter,
            negative,
        }));
    };
    for p in [NODE, PROPERTY, NOT] {
        add(g.objects(node, p), p, p == NOT);
    }
    for p in [AND, OR, XONE] {
        for list in g.objects(node, p) {
            let members = read_list(g, &list).map_err(|e| invalid(node, e))?;
            add(members, p, p == XONE);
        }
    }
    let counted = !g.objects(node, QUALIFIED_MAX_COUNT).is_empty();
    let parameter = if counted {
        QUALIFIED_MAX_COUNT
    } else {
        QUALIFIED_VALUE_SHAPE
    };
    add(g.objects(node, QUALIFIED_VALUE_SHAPE), parameter, counted);
    let siblings = siblings(g, node).into_iter().collect();
    add(siblings, QUALIFIED_VALUE_SHAPES_DISJOINT, true);
    Ok(out)
}

/// The sibling shapes of `node` (section 4.7.3 of the Recommendation) if its qualified value
/// shape is disjoint with them: the qualified value shapes of the other property shapes of the
/// shapes that have `node` as a property.
fn siblings(g: &Triples, node: &Arc<str>) -> BTreeSet<Arc<str>> {
    let mut out: BTreeSet<Arc<str>> = BTreeSet::new();
    let disjoint = g.objects(node, QUALIFIED_VALUE_SHAPES_DISJOINT);
    if disjoint.iter().any(|v| &**v == TRUE) {
        for parent in g.subjects(PROPERTY, node) {
            for p in g.objects(&parent, PROPERTY) {
                out.extend(g.objects(&p, QUALIFIED_VALUE_SHAPE));
            }
        }
        for own in g.objects(node, QUALIFIED_VALUE_SHAPE) {
            out.remove(&own);
        }
    }
    out
}

/// A shape and, if it refers to itself, the number of its cycle: the shapes that refer to each other
/// share one.
struct Ordered {
    node: Arc<str>,
    cycle: Option<u32>,
}

/// The shapes that validating `roots` leads to, each after the shapes it refers to, except those of
/// its own cycle. Fails if a cycle has a negative reference or if shapes nest too deep.
fn in_order(g: &Triples, roots: &BTreeSet<Arc<str>>) -> Result<Vec<Ordered>> {
    // The strongly connected components, by Tarjan's algorithm.
    struct Visit {
        node: Arc<str>,
        references: std::vec::IntoIter<Reference>,
        index: usize,
        /// The first shape on the way here that it leads back to.
        low: usize,
        /// Levels of the cycles that it refers to, as far as they are known.
        below: usize,
    }
    let mut out: Vec<Ordered> = Vec::new();
    let mut cycles = 0;
    let mut levels: HashMap<Arc<str>, usize> = HashMap::new();
    let mut indexes: HashMap<Arc<str>, usize> = HashMap::new();
    // The shapes that are not in a finished component yet, in the order of their visits.
    let mut open: Vec<Arc<str>> = Vec::new();
    let visit = |node: &Arc<str>, open: &mut Vec<Arc<str>>| -> Result<Visit> {
        let index = open.len();
        open.push(node.clone());
        Ok(Visit {
            node: node.clone(),
            references: references(g, node)?.into_iter(),
            index,
            low: index,
            below: 0,
        })
    };
    for root in roots {
        if levels.contains_key(root) {
            continue;
        }
        indexes.insert(root.clone(), open.len());
        let mut stack = vec![visit(root, &mut open)?];
        while let Some(top) = stack.last_mut() {
            if let Some(next) = top.references.next() {
                if let Some(&level) = levels.get(&next.shape) {
                    top.below = top.below.max(level);
                } else if let Some(&index) = indexes.get(&next.shape) {
                    top.low = top.low.min(index);
                } else {
                    indexes.insert(next.shape.clone(), open.len());
                    stack.push(visit(&next.shape, &mut open)?);
                }
                continue;
            }
            let done = stack.pop().expect("the shape just visited");
            let mut below = done.below;
            if done.low == done.index {
                let members = open.split_off(done.index);
                below += 1;
                if below > MAX_LEVELS {
                    return Err(invalid(
                        &done.node,
                        format!("shapes nest more than {MAX_LEVELS} levels deep"),
                    ));
                }
                let recursive = check_cycle(g, &members)?;
                let cycle = recursive.then_some(cycles);
                cycles += u32::from(recursive);
                for node in members {
                    levels.insert(node.clone(), below);
                    out.push(Ordered { node, cycle });
                }
            }
            if let Some(parent) = stack.last_mut() {
                if done.low < done.index {
                    parent.low = parent.low.min(done.low);
                }
                parent.below = parent.below.max(below);
            }
        }
    }
    Ok(out)
}

/// Whether the shapes `members`, which lead to each other, refer to themselves; an error if one of
/// these references is negative.
///
/// SHACL leaves the validation of recursive shapes undefined. A cycle without a negative reference
/// has a greatest solution: the largest set of nodes for each shape such that each of them meets the
/// constraints, given that these nodes conform. So a node fails for a reason that can be shown, and
/// not because its failure is assumed (ShEx defines the same). With a negative reference, that a
/// node conforms can follow from its not conforming, and proposals differ in what that means.
fn check_cycle(g: &Triples, members: &[Arc<str>]) -> Result<bool> {
    let inside: HashSet<&Arc<str>> = members.iter().collect();
    let mut recursive = false;
    for from in members {
        for r in references(g, from)? {
            if !inside.contains(&r.shape) {
                continue;
            }
            recursive = true;
            if r.negative {
                let mut cycle = vec![&**from];
                let back = way(g, &inside, &r.shape, from)?;
                cycle.extend(back.iter().map(|n| &**n));
                return Err(Error::InvalidArgument(format!(
                    "the shapes graph is recursive through <{}> ({}): whether a node conforms would \
                     depend on nodes that do not. SHACL leaves the validation of recursive shapes \
                     undefined, and Chronograph supports it without sh:not, sh:xone, \
                     sh:qualifiedMaxCount and sh:qualifiedValueShapesDisjoint on the cycle",
                    r.parameter,
                    cycle.join(" -> ")
                )));
            }
        }
    }
    Ok(recursive)
}

/// The shortest way of references from `from` to `to`, both included, among the shapes `inside`.
fn way(
    g: &Triples,
    inside: &HashSet<&Arc<str>>,
    from: &Arc<str>,
    to: &Arc<str>,
) -> Result<Vec<Arc<str>>> {
    let mut before: HashMap<Arc<str>, Arc<str>> = HashMap::new();
    let mut queue = VecDeque::from([from.clone()]);
    let mut seen = HashSet::from([from.clone()]);
    while let Some(node) = queue.pop_front() {
        if node == *to {
            break;
        }
        for r in references(g, &node)? {
            if inside.contains(&r.shape) && seen.insert(r.shape.clone()) {
                before.insert(r.shape.clone(), node.clone());
                queue.push_back(r.shape);
            }
        }
    }
    let mut out = vec![to.clone()];
    while let Some(node) = before.get(out.last().expect("the end")) {
        out.push(node.clone());
    }
    out.reverse();
    Ok(out)
}

/// Finds the shapes with [`Shape::can_fail`]. As they are [`in_order`], those of a cycle, which lead to
/// each other, come one after the other.
fn find_failures(shapes: &mut [Shape]) {
    let mut start = 0;
    while let Some(first) = shapes.get(start) {
        let cycle = |s: &&Shape| first.cycle.is_some() && s.cycle == first.cycle;
        let end = start + shapes[start..].iter().take_while(cycle).count().max(1);
        let mut constraints = shapes[start..end].iter().flat_map(|s| &s.constraints);
        let any = constraints.any(|c| {
            matches!(c, Constraint::Sparql(_))
                || c.references().any(|t| shapes[t as usize].can_fail)
        });
        shapes[start..end].iter_mut().for_each(|s| s.can_fail = any);
        start = end;
    }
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

    fn list(&self, node: &str, head: &Arc<str>) -> Result<Vec<Arc<str>>> {
        read_list(self.g, head).map_err(|e| invalid(node, e))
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
    fn compile(&mut self, Ordered { node, cycle }: &Ordered) -> Result<Shape> {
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
            shape.constraints = self.constraints(node, entry, value)?;
            self.queries(&mut shape)?;
        }
        Ok(shape)
    }

    /// Whether queries check the shape `node`.
    fn has_queries(&self, node: &str) -> bool {
        !self.g.objects(node, SPARQL).is_empty()
            || self.components.iter().any(|c| c.applies(self.g, node))
    }

    /// The constraints of `sh:sparql` and of the components that the shapes graph defines.
    fn queries(&mut self, shape: &mut Shape) -> Result<()> {
        let mut found = Vec::new();
        let path = shape.path.as_deref();
        for node in self.g.objects(&shape.node, SPARQL) {
            found.extend(sparql::constraint(self.g, &shape.node, &node, path)?);
        }
        for c in self.components {
            found.extend(c.constraints(self.g, &shape.node, path)?);
        }
        for c in found {
            let (query, origins) = c.origins(shape.entry, shape.value);
            let mut reads = QueryReads {
                compiler: self,
                state: shape.entry,
            };
            query.reads(origins, &mut reads);
            shape.constraints.push(Constraint::Sparql(Arc::new(c)));
        }
        Ok(())
    }

    /// The shape `value` that `node` refers to with `param`; nodes in state `from` are checked
    /// against it.
    fn refer(
        &mut self,
        node: &Arc<str>,
        param: &str,
        value: &Arc<str>,
        from: u32,
    ) -> Result<ShapeId> {
        if !is_resource(value) {
            return Err(invalid(
                node,
                format!("{value} in <{param}> is not a shape (an IRI or a blank node)"),
            ));
        }
        let property_shape = !self.g.objects(value, PATH).is_empty();
        if param == NODE && property_shape {
            return Err(invalid(
                node,
                format!("its sh:node {value} is not a node shape (it has an sh:path)"),
            ));
        }
        if param == PROPERTY && !property_shape {
            return Err(invalid(
                node,
                format!("its sh:property {value} is not a property shape (it has no sh:path)"),
            ));
        }
        if self.checking {
            return Ok(ShapeId::MAX);
        }
        let id = self.ids[value];
        self.access.edge(from, Step::Eps, self.entries[id as usize]);
        Ok(id)
    }

    fn constraints(&mut self, node: &Arc<str>, entry: u32, value: u32) -> Result<Vec<Constraint>> {
        let g = self.g;
        let mut out = Vec::new();
        for c in g.objects(node, CLASS) {
            let c = iri(node, CLASS, &c)?;
            self.classes.insert(c.clone());
            self.reads_at(value).types = true;
            out.push(Constraint::Class(c));
        }
        let datatypes = g.objects(node, DATATYPE);
        for d in datatypes {
            out.push(Constraint::Datatype(iri(node, DATATYPE, &d)?));
        }
        for k in g.objects(node, NODE_KIND) {
            let bits = match &*k {
                IRI => KIND_IRI,
                BLANK_NODE => KIND_BLANK,
                LITERAL => KIND_LITERAL,
                BLANK_NODE_OR_IRI => KIND_BLANK | KIND_IRI,
                BLANK_NODE_OR_LITERAL => KIND_BLANK | KIND_LITERAL,
                IRI_OR_LITERAL => KIND_IRI | KIND_LITERAL,
                _ => return Err(invalid(node, format!("{k} is not a node kind"))),
            };
            out.push(Constraint::NodeKind(bits));
        }
        for (param, make) in [
            (MIN_COUNT, Constraint::MinCount as fn(u64) -> Constraint),
            (MAX_COUNT, Constraint::MaxCount),
            (MIN_LENGTH, Constraint::MinLength),
            (MAX_LENGTH, Constraint::MaxLength),
        ] {
            for v in g.objects(node, param) {
                out.push(make(count(node, param, &v)?));
            }
        }
        for (param, make) in [
            (
                MIN_EXCLUSIVE,
                Constraint::MinExclusive as fn(Bound) -> Constraint,
            ),
            (MIN_INCLUSIVE, Constraint::MinInclusive),
            (MAX_EXCLUSIVE, Constraint::MaxExclusive),
            (MAX_INCLUSIVE, Constraint::MaxInclusive),
        ] {
            for v in g.objects(node, param) {
                let Some((lexical, datatype)) = literal_parts(&v) else {
                    return Err(invalid(
                        node,
                        format!("the value {v} of <{param}> is not a literal"),
                    ));
                };
                let value = xsd::parse(&lexical, &datatype).and_then(|r| r.ok());
                out.push(make(Bound { literal: v, value }));
            }
        }
        let flags = match self.one(node, FLAGS)? {
            Some(f) => string(node, FLAGS, &f)?,
            None => String::new(),
        };
        let compile = |pattern: &str| {
            Regex::new(pattern, &flags).map_err(|e| match e {
                Error::InvalidArgument(why) => invalid(node, why),
                other => other,
            })
        };
        let patterns = g.objects(node, PATTERN);
        if patterns.is_empty() && !flags.is_empty() {
            compile("")?;
        }
        for p in patterns {
            let re = compile(&string(node, PATTERN, &p)?)?;
            out.push(Constraint::Pattern(Arc::new(re)));
        }
        for list in g.objects(node, LANGUAGE_IN) {
            let mut ranges = Vec::new();
            for item in self.list(node, &list)? {
                ranges.push(string(node, LANGUAGE_IN, &item)?.to_ascii_lowercase());
            }
            out.push(Constraint::LanguageIn(ranges));
        }
        for v in g.objects(node, UNIQUE_LANG) {
            if boolean(node, UNIQUE_LANG, &v)? {
                out.push(Constraint::UniqueLang);
            }
        }
        for (param, make) in [
            (EQUALS, Constraint::Equals as fn(Arc<str>) -> Constraint),
            (DISJOINT, Constraint::Disjoint),
            (LESS_THAN, Constraint::LessThan),
            (LESS_THAN_OR_EQUALS, Constraint::LessThanOrEquals),
        ] {
            for p in g.objects(node, param) {
                let p = iri(node, param, &p)?;
                self.reads_at(entry).out.push(p.clone());
                out.push(make(p));
            }
        }
        for s in g.objects(node, NOT) {
            out.push(Constraint::Not(self.refer(node, NOT, &s, value)?));
        }
        for (param, make) in [
            (AND, Constraint::And as fn(Vec<ShapeId>) -> Constraint),
            (OR, Constraint::Or),
            (XONE, Constraint::Xone),
        ] {
            for list in g.objects(node, param) {
                let mut ids = Vec::new();
                for member in self.list(node, &list)? {
                    ids.push(self.refer(node, param, &member, value)?);
                }
                out.push(make(ids));
            }
        }
        for s in g.objects(node, NODE) {
            out.push(Constraint::Node(self.refer(node, NODE, &s, value)?));
        }
        for s in g.objects(node, PROPERTY) {
            out.push(Constraint::Property(self.refer(node, PROPERTY, &s, value)?));
        }
        self.qualified(node, value, &mut out)?;
        let mut ignored = Vec::new();
        if let Some(list) = self.one(node, IGNORED_PROPERTIES)? {
            for p in self.list(node, &list)? {
                ignored.push(iri(node, IGNORED_PROPERTIES, &p)?);
            }
        }
        if let Some(c) = self.one(node, CLOSED)?
            && boolean(node, CLOSED, &c)?
        {
            let mut allowed = BTreeSet::from_iter(ignored);
            for p in g.objects(node, PROPERTY) {
                for path in g.objects(&p, PATH) {
                    if is_resource(&path) && !path.starts_with("_:") {
                        allowed.insert(path);
                    }
                }
            }
            self.closed = true;
            self.reads_at(value).all_out = true;
            out.push(Constraint::Closed(allowed));
        }
        for v in g.objects(node, HAS_VALUE) {
            out.push(Constraint::HasValue(v));
        }
        for list in g.objects(node, IN) {
            let list = self.list(node, &list)?;
            out.push(Constraint::In(list.into_iter().collect()));
        }
        Ok(out)
    }

    /// `sh:qualifiedValueShape` with `sh:qualifiedMinCount` and/or `sh:qualifiedMaxCount`.
    fn qualified(&mut self, node: &Arc<str>, value: u32, out: &mut Vec<Constraint>) -> Result<()> {
        let min = match self.one(node, QUALIFIED_MIN_COUNT)? {
            Some(v) => Some(count(node, QUALIFIED_MIN_COUNT, &v)?),
            None => None,
        };
        let max = match self.one(node, QUALIFIED_MAX_COUNT)? {
            Some(v) => Some(count(node, QUALIFIED_MAX_COUNT, &v)?),
            None => None,
        };
        if let Some(v) = self.one(node, QUALIFIED_VALUE_SHAPES_DISJOINT)? {
            boolean(node, QUALIFIED_VALUE_SHAPES_DISJOINT, &v)?;
        }
        let Some(shape) = self.one(node, QUALIFIED_VALUE_SHAPE)? else {
            return Ok(());
        };
        let mut sibling_ids = Vec::new();
        for s in &self.g.sorted(siblings(self.g, node)) {
            sibling_ids.push(self.refer(node, QUALIFIED_VALUE_SHAPE, s, value)?);
        }
        let shape = self.refer(node, QUALIFIED_VALUE_SHAPE, &shape, value)?;
        if let Some(count) = min {
            out.push(Constraint::QualifiedMin {
                shape,
                count,
                siblings: sibling_ids.clone(),
            });
        }
        if let Some(count) = max {
            out.push(Constraint::QualifiedMax {
                shape,
                count,
                siblings: sibling_ids,
            });
        }
        Ok(())
    }
}

/// Puts what a query reads into the access automaton.
struct QueryReads<'c, 'g> {
    compiler: &'c mut Compiler<'g>,
    /// The state of the focus nodes that the query is for.
    state: u32,
}

impl prebound::Reads for QueryReads<'_, '_> {
    fn follow(&mut self, from: u32, path: &Path, inverse: bool) -> u32 {
        let to = self.compiler.state();
        self.compiler.access.path(path, inverse, from, to);
        to
    }

    fn merge(&mut self, states: &[u32]) -> u32 {
        let to = self.compiler.state();
        for &from in states {
            self.compiler.access.edge(from, Step::Eps, to);
        }
        to
    }

    fn around(&mut self, state: u32) {
        self.compiler.closed = true;
        let reads = self.compiler.reads_at(state);
        reads.all_out = true;
        reads.all_in = true;
    }

    fn anywhere(&mut self, s: Option<&str>, p: Option<&str>, o: Option<&str>) {
        self.compiler.closed |= p.is_none();
        let pattern = [s, p, o].map(|t| t.map(Arc::from));
        self.compiler.reads_at(self.state).anywhere.push(pattern);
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
        for (s, list) in g.with_predicate(p) {
            out.extend(read_list(g, list).map_err(|e| invalid(s, e))?);
        }
    }
    out.retain(|node| is_resource(node));
    Ok(out)
}

/// Checks the values that the shapes `shapes` give the parameters of components: "shapes that do not
/// conform with the constraints declared for the parameters are ill-formed" (section 6.2.1). A
/// declaration is a property shape, which the shapes graph is validated against.
fn check_parameters(
    g: &Triples,
    kinds: &Kinds,
    components: &[Component],
    shapes: &BTreeSet<Arc<str>>,
) -> Result<()> {
    let declared = components.iter().flat_map(|c| &c.parameters);
    let nodes: BTreeSet<Arc<str>> = declared.map(|p| p.node.clone()).collect();
    let c = Compiler::run(g, kinds, components, &in_order(g, &nodes)?, false)?;
    if c.shapes.iter().all(|s| s.constraints.is_empty()) {
        return Ok(());
    }
    let ids = c.ids;
    let compiled = Compiled {
        shapes: c.shapes,
        roots: Vec::new(),
        access: c.access,
        reads: c.reads,
        classes: Vec::new(),
        closed: c.closed,
        predicates: BTreeSet::new(),
        hazards: None,
        entailments: BTreeSet::new(),
    };
    let snapshot = g.snapshot()?;
    let graphs = Graphs::default();
    let data = Data::Asserted(Asserted::new(&snapshot, &graphs));
    let mut ev = Eval::new(&compiled, data, &Shared::All);
    for shape in shapes {
        for component in components.iter().filter(|c| c.applies(g, shape)) {
            for p in &component.parameters {
                let results = ev.validate(ids[&p.node], shape);
                if let Some(e) = ev.error.take() {
                    return Err(e);
                }
                if let Some(r) = results.first() {
                    let value = r.value().unwrap_or("(its values)");
                    return Err(invalid(
                        shape,
                        format!(
                            "the value {value} of <{}> breaks a constraint of the parameter ({})",
                            p.path,
                            r.constraint_component()
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Compiles the shapes graph `g`.
pub(crate) fn compile(g: &Triples) -> Result<Compiled> {
    let kinds = Kinds {
        node_shapes: g.instances(NODE_SHAPE),
        property_shapes: g.instances(PROPERTY_SHAPE),
    };
    let shapes = shape_nodes(g)?;
    // Implicit class targets: classes that are declared as shapes (section 2.1.3.3). What is a shape
    // for another reason, such as a parameter, has no such target.
    let mut implicit = g.instances(RDFS_CLASS);
    implicit.retain(|c| kinds.node_shapes.contains(c) || kinds.property_shapes.contains(c));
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
    let mut c = Compiler::run(g, &kinds, &components, &in_order(g, &targeted)?, false)?;
    let mut roots = Vec::new();
    for node in &targeted {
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

//! Compiles a shapes graph: which nodes are shapes, their targets, paths and constraints, and
//! the access automaton that tells which focus nodes a change of the data graph can affect.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::path::{self, Automaton, Path, Step, read_list};
use super::vocab::*;
use crate::error::{Error, Result};
use crate::rdf::xsd;
use crate::rdf::{RDF_DIR_LANG_STRING, RDF_LANG_STRING, RDF_TYPE, TermRef};
use crate::regex::Regex;

/// Pairs of node IDs by node ID: `(predicate, object)` by subject, `(predicate, subject)` by
/// object, `(subject, object)` by predicate.
type Pairs = HashMap<Arc<str>, Vec<(Arc<str>, Arc<str>)>>;

/// The triples of the shapes graph, indexed both ways.
#[derive(Default)]
pub(crate) struct Triples {
    out: Pairs,
    inc: Pairs,
    by_predicate: Pairs,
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
        for v in t
            .out
            .values_mut()
            .chain(t.inc.values_mut())
            .chain(t.by_predicate.values_mut())
        {
            v.sort();
            v.dedup();
        }
        t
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

    /// The SHACL instances of `class` (`rdf:type/rdfs:subClassOf*`).
    fn instances(&self, class: &str) -> BTreeSet<Arc<str>> {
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
    In(Vec<Arc<str>>),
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
    /// The state at the value nodes (`entry` for node shapes).
    pub(crate) value: u32,
}

/// What evaluating a shape reads at a node in a state of the access automaton, besides the
/// transitions leaving the state.
#[derive(Clone, Debug, Default)]
pub(crate) struct Reads {
    /// The `rdf:type` objects (`sh:class`).
    pub(crate) types: bool,
    /// Every triple of the node as subject (`sh:closed`).
    pub(crate) all_out: bool,
    /// The objects with these predicates (property pair constraints).
    pub(crate) out: Vec<Arc<str>>,
}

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
    /// Whether some shape is closed (it reads every predicate).
    pub(crate) closed: bool,
    /// Predicates the shapes read (paths, property pairs, targets, and `rdf:type` and
    /// `rdfs:subClassOf` when classes matter).
    pub(crate) predicates: BTreeSet<Arc<str>>,
}

impl Compiled {
    /// Whether a validation reads triples with the predicate `p`.
    pub(crate) fn reads_predicate(&self, p: &str) -> bool {
        self.closed || self.predicates.contains(p)
    }
}

fn invalid(node: &str, why: impl std::fmt::Display) -> Error {
    Error::InvalidArgument(format!(
        "the shapes graph is not well-formed: shape {node}: {why}"
    ))
}

fn literal_parts(id: &str) -> Option<(String, String)> {
    match TermRef::parse(id).ok()? {
        TermRef::Literal(l) => Some((l.lexical.into_owned(), l.datatype.to_string())),
        _ => None,
    }
}

fn is_resource(id: &str) -> bool {
    !id.starts_with('"') && !id.starts_with("<<(")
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

/// The shapes that validating `node` leads to: those its parameters refer to and, for
/// `sh:qualifiedValueShapesDisjoint`, their siblings. A deactivated shape leads to none, because
/// every node conforms to it. (Values that are no shapes are left to [`Compiler::refer`].)
fn references(g: &Triples, node: &Arc<str>) -> Result<Vec<Arc<str>>> {
    if g.objects(node, DEACTIVATED).iter().any(|v| &**v == TRUE) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for p in [NOT, NODE, PROPERTY, QUALIFIED_VALUE_SHAPE] {
        out.extend(g.objects(node, p));
    }
    for p in [AND, OR, XONE] {
        for list in g.objects(node, p) {
            out.extend(read_list(g, &list).map_err(|e| invalid(node, e))?);
        }
    }
    out.extend(siblings(g, node));
    out.retain(|s| is_resource(s));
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

/// The shapes that validating `roots` leads to, each after the shapes it refers to. Fails if a
/// shape refers to itself or nests too deep.
fn in_order(g: &Triples, roots: &BTreeSet<Arc<str>>) -> Result<Vec<Arc<str>>> {
    struct Visit {
        node: Arc<str>,
        references: std::vec::IntoIter<Arc<str>>,
        /// Levels of the shapes it refers to, as far as they are known.
        below: usize,
    }
    let visit = |node: &Arc<str>| -> Result<Visit> {
        Ok(Visit {
            node: node.clone(),
            references: references(g, node)?.into_iter(),
            below: 0,
        })
    };
    let mut out = Vec::new();
    let mut levels: HashMap<Arc<str>, usize> = HashMap::new();
    let mut open: HashSet<Arc<str>> = HashSet::new();
    for root in roots {
        if levels.contains_key(root) {
            continue;
        }
        open.insert(root.clone());
        let mut stack = vec![visit(root)?];
        while let Some(top) = stack.last_mut() {
            if let Some(next) = top.references.next() {
                if let Some(&l) = levels.get(&next) {
                    top.below = top.below.max(l);
                } else if open.insert(next.clone()) {
                    stack.push(visit(&next)?);
                } else {
                    let cycle: Vec<&str> = stack
                        .iter()
                        .map(|v| &*v.node)
                        .skip_while(|n| **n != *next)
                        .chain([&*next])
                        .collect();
                    return Err(Error::InvalidArgument(format!(
                        "the shapes graph is recursive ({}); SHACL leaves the validation of \
                         recursive shapes undefined, and Chronograph does not support it",
                        cycle.join(" -> ")
                    )));
                }
                continue;
            }
            let done = stack.pop().expect("the shape just visited");
            let level = done.below + 1;
            if level > MAX_LEVELS {
                return Err(invalid(
                    &done.node,
                    format!("shapes nest more than {MAX_LEVELS} levels deep"),
                ));
            }
            if let Some(parent) = stack.last_mut() {
                parent.below = parent.below.max(level);
            }
            open.remove(&done.node);
            levels.insert(done.node.clone(), level);
            out.push(done.node);
        }
    }
    Ok(out)
}

struct Compiler<'g> {
    g: &'g Triples,
    kinds: &'g Kinds,
    /// Whether the shapes are only checked. Then the parameters of deactivated shapes count as
    /// well, and references are not followed, so that nothing else of the result has a meaning.
    checking: bool,
    shapes: Vec<Shape>,
    ids: HashMap<Arc<str>, ShapeId>,
    access: Automaton,
    reads: Vec<Reads>,
    classes: BTreeSet<Arc<str>>,
    closed: bool,
}

impl<'g> Compiler<'g> {
    /// Compiles `nodes`, which are [`in_order`], or only checks them.
    fn run(g: &'g Triples, kinds: &'g Kinds, nodes: &[Arc<str>], checking: bool) -> Result<Self> {
        let mut c = Compiler {
            g,
            kinds,
            checking,
            shapes: Vec::with_capacity(nodes.len()),
            ids: HashMap::with_capacity(nodes.len()),
            access: Automaton::default(),
            reads: Vec::new(),
            classes: BTreeSet::new(),
            closed: false,
        };
        for node in nodes {
            let shape = c.compile(node)?;
            c.ids.insert(node.clone(), c.shapes.len() as ShapeId);
            c.shapes.push(shape);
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

    fn compile(&mut self, node: &Arc<str>) -> Result<Shape> {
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
            let text = [xsd::STRING, RDF_LANG_STRING, RDF_DIR_LANG_STRING];
            if !literal_parts(&m).is_some_and(|(_, datatype)| text.contains(&&*datatype)) {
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
        let entry = self.state();
        let value = match &path {
            Some(p) => {
                let v = self.state();
                self.access.path(p, false, entry, v);
                v
            }
            None => entry,
        };
        let mut shape = Shape {
            node: node.clone(),
            path,
            targets,
            deactivated,
            severity,
            messages: messages.into(),
            constraints: Vec::new(),
            entry,
            value,
        };
        // Every node conforms to a deactivated shape, but its parameters are checked.
        if !deactivated || self.checking {
            shape.constraints = self.constraints(node, entry, value)?;
        }
        Ok(shape)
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
        let entry = self.shapes[id as usize].entry;
        self.access.edge(from, Step::Eps, entry);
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
        for p in g.objects(node, PATTERN) {
            let pattern = string(node, PATTERN, &p)?;
            let re = Regex::new(&pattern, &flags).map_err(|e| match e {
                Error::InvalidArgument(why) => invalid(node, why),
                other => other,
            })?;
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
            out.push(Constraint::In(self.list(node, &list)?));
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
        for s in &siblings(self.g, node) {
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

/// Compiles the shapes graph `g`.
pub(crate) fn compile(g: &Triples) -> Result<Compiled> {
    let kinds = Kinds {
        node_shapes: g.instances(NODE_SHAPE),
        property_shapes: g.instances(PROPERTY_SHAPE),
    };
    let shapes = shape_nodes(g)?;
    // Implicit class targets: shapes that are also classes.
    let classes = g.instances(RDFS_CLASS);
    let implicit: BTreeSet<Arc<str>> = shapes.intersection(&classes).cloned().collect();
    if let Some(node) = implicit.iter().find(|node| node.starts_with("_:")) {
        return Err(invalid(
            node,
            "it is also a class, whose instances it targets, so it must be an IRI",
        ));
    }
    // Every shape is checked, also a definition that no target leads to (yet).
    Compiler::run(g, &kinds, &in_order(g, &shapes)?, true)?;
    // Only what the targets lead to is compiled for validation: the rest must not add to the
    // predicates and classes whose changes matter.
    let mut targeted = implicit.clone();
    for p in TARGETS {
        targeted.extend(g.with_predicate(p).iter().map(|(s, _)| s.clone()));
    }
    let mut c = Compiler::run(g, &kinds, &in_order(g, &targeted)?, false)?;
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
    Ok(Compiled {
        shapes: c.shapes,
        roots,
        access: c.access,
        reads: c.reads,
        classes: c.classes.into_iter().collect(),
        closed: c.closed,
        predicates,
    })
}

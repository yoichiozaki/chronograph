//! SHACL validation (W3C Recommendation, 20 July 2017) of the RDF a snapshot holds, kept
//! current as the data changes.
//!
//! [`Shapes`] compiles a shapes graph: its targets (`sh:targetNode`, `sh:targetClass` with
//! subclasses, `sh:targetSubjectsOf`, `sh:targetObjectsOf` and implicit class targets), node
//! and property shapes with every path form, every constraint component of SHACL Core,
//! severities, messages and `sh:deactivated`, and SHACL-SPARQL: constraints that are queries
//! (`sh:sparql`) and constraint components defined by queries. [`Validator`] validates a snapshot (the data graph
//! is its default graph, or a selection of its graphs) and follows versions with
//! [`Validator::at`]: only the focus nodes whose results a change can affect are validated again,
//! found by searching the shapes' paths backwards from the changed triples; the results always
//! equal a fresh validation of the target version.
//!
//! ```
//! use chronograph_core::rdf::{self, Format, ParseOptions};
//! use chronograph_core::shacl::{Shapes, Validator};
//! use chronograph_core::{UpdateMode, UpdatePolicy};
//!
//! let shapes = Shapes::parse(r#"
//!     @prefix sh: <http://www.w3.org/ns/shacl#> .
//!     @prefix ex: <http://example.org/> .
//!     ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
//!         sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:pattern "^[A-Z]" ] .
//! "#, Format::Turtle, None)?;
//! let doc = "<http://example.org/ann> a <http://example.org/Person> ; <http://example.org/name> \"Ann\" .";
//! let mut g = chronograph_core::Graph::new_multi(true);
//! rdf::load_into(&mut g, doc, Format::Turtle, &ParseOptions::default())?;
//! let v1 = g.commit("v1");
//! let validator = Validator::build_with(&v1, &shapes, UpdatePolicy::Dynamic, None)?;
//! assert!(validator.conforms());
//!
//! rdf::load_into(&mut g, &doc.replace("Ann", "ann"), Format::Turtle, &ParseOptions::default())?;
//! let next = validator.at(&g.commit("v2"))?;
//! assert_eq!(next.mode(), UpdateMode::Incremental);
//! assert_eq!(next.results().len(), 1);
//! assert_eq!(next.results()[0].constraint_component(), "http://www.w3.org/ns/shacl#PatternConstraintComponent");
//! # Ok::<(), chronograph_core::Error>(())
//! ```
//!
//! # The data graph
//!
//! The data graph is the set of triples of the default graph of the snapshot (see
//! [`crate::rdf`]), of the named graph given to [`Validator::build_with`], or of the graphs given
//! to [`Validator::build_on`]. Annotations folded into edge attributes are not part of it, and
//! neither are the triples of other graphs. The shapes graph is selected in the same way
//! ([`Shapes::from_snapshot_graphs`]), so ontologies, shapes and data can share a snapshot:
//!
//! ```
//! use chronograph_core::UpdatePolicy;
//! use chronograph_core::rdf::{self, Format, Graphs, ParseOptions};
//! use chronograph_core::shacl::{Shapes, Validator};
//!
//! let kb = rdf::parse(r#"
//!     PREFIX : <http://example.org/>
//!     PREFIX sh: <http://www.w3.org/ns/shacl#>
//!     PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
//!     <urn:onto> { :Cat rdfs:subClassOf :Animal . }
//!     <urn:shapes> { :Named sh:targetClass :Animal ; sh:property [ sh:path :name ; sh:minCount 1 ] . }
//!     <urn:data> { :tom a :Cat . }
//! "#, Format::TriG, &ParseOptions::default(), "")?;
//! let shapes = Shapes::from_snapshot_graphs(&kb, &Graphs::named("urn:shapes")?)?;
//! // The class of tom is an animal by the ontology.
//! let graphs = Graphs::union([Some("urn:onto"), Some("urn:data")])?;
//! let v = Validator::build_on(&kb, &graphs, &shapes, UpdatePolicy::Dynamic)?;
//! assert_eq!(v.results()[0].focus_node(), "http://example.org/tom");
//! # Ok::<(), chronograph_core::Error>(())
//! ```
//!
//! # Queries
//!
//! The queries of a shapes graph run on [`crate::sparql`], with the focus node as `$this`, a value
//! node as `$value` in `ASK` queries, the path of a property shape as `$PATH` and the parameters of a
//! constraint component as variables. They read the data graph as their default graph. An update
//! validates again the focus nodes that the patterns of a query connect to a changed triple:
//!
//! ```
//! use chronograph_core::rdf::{self, Format, ParseOptions};
//! use chronograph_core::shacl::{Shapes, Validator};
//! use chronograph_core::{Graph, UpdatePolicy};
//!
//! let shapes = Shapes::parse(r#"
//!     @prefix sh: <http://www.w3.org/ns/shacl#> .
//!     @prefix ex: <http://example.org/> .
//!     ex:Meeting sh:targetSubjectsOf ex:room ; sh:sparql [
//!         sh:message "{$this} and {?value} need one room at the same time." ;
//!         sh:select """PREFIX ex: <http://example.org/>
//!             SELECT $this ?value { $this ex:room ?r ; ex:at ?t . ?value ex:room ?r ; ex:at ?t
//!                                   FILTER ($this != ?value) }""" ] .
//! "#, Format::Turtle, None)?;
//! let doc = "PREFIX ex: <http://example.org/>
//!     ex:a ex:room ex:R1 ; ex:at 9 . ex:b ex:room ex:R1 ; ex:at 10 . ex:c ex:room ex:R2 ; ex:at 9 .";
//! let mut g = Graph::new_multi(true);
//! rdf::load_into(&mut g, doc, Format::Turtle, &ParseOptions::default())?;
//! let v = Validator::build_with(&g.commit("plan"), &shapes, UpdatePolicy::Dynamic, None)?;
//! assert!(v.conforms());
//! rdf::load_into(&mut g, &doc.replace("10", "9"), Format::Turtle, &ParseOptions::default())?;
//! let v = v.at(&g.commit("b is earlier"))?;
//! assert_eq!(v.results()[1].value(), Some("http://example.org/a"));
//! assert_eq!(v.stats().validated_focus_nodes, 2); // a and b, not c
//! # Ok::<(), chronograph_core::Error>(())
//! ```
//!
//! What the Recommendation does not allow in such a query is an error of the shapes graph, and so
//! are `$shapesGraph` and `$currentShape`, which are optional, and functions with other results for the
//! same data (`NOW`, `RAND`, `UUID`, `STRUUID`, `BNODE`).
//!
//! # Limits
//!
//! SHACL leaves the validation of recursive shapes undefined. Here a shape that refers to itself has
//! its greatest solution: a node conforms unless something shows that it does not. On a cycle
//! through `sh:not`, `sh:xone`, `sh:qualifiedMaxCount` or `sh:qualifiedValueShapesDisjoint` that is
//! no definition, and such shapes are rejected, with or without a target. `sh:datatype` checks the
//! lexical forms of the datatypes [`crate::rdf::xsd`] supports; literals of other datatypes are taken
//! as well-formed. `sh:pattern` uses [`crate::regex`].

mod data;
mod deps;
mod eval;
mod path;
mod report;
mod shapes;
mod sparql;
mod vocab;

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, OnceLock};

use crate::datalog::tree::Tree;
use crate::diff::compose_all;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rdf::{self, Dataset, Format, Graphs, RDF_TYPE, RdfView};
use crate::sssp::{UpdateMode, UpdatePolicy};
use crate::symbols::Handle;
use crate::version::{VersionId, VersionMeta, descendant_path};

use data::Data;
use eval::Eval;
use shapes::{Compiled, Triples};

pub use path::Path;

/// The SHACL namespace.
pub const SH: &str = "http://www.w3.org/ns/shacl#";

/// A compiled shapes graph. Cloning is `O(1)`; shapes can be shared by any number of
/// validators and threads.
#[derive(Clone)]
pub struct Shapes {
    inner: Arc<ShapesInner>,
}

struct ShapesInner {
    compiled: Compiled,
    index: deps::Index,
}

impl fmt::Debug for Shapes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shapes")
            .field("shapes", &self.inner.compiled.shapes.len())
            .field("targeted", &self.inner.compiled.roots.len())
            .finish()
    }
}

impl Shapes {
    fn from_triples(t: Triples) -> Result<Shapes> {
        let compiled = shapes::compile(&t)?;
        let index = deps::Index::new(&compiled);
        Ok(Shapes {
            inner: Arc::new(ShapesInner { compiled, index }),
        })
    }

    /// The shapes of the default graph of a snapshot that holds RDF.
    /// `InvalidArgument` for a shapes graph that is not well-formed (with the reason); every shape
    /// is checked, whether or not a target leads to it.
    pub fn from_snapshot(snapshot: &Snapshot) -> Result<Shapes> {
        Shapes::from_snapshot_graphs(snapshot, &Graphs::default())
    }

    /// [`Shapes::from_snapshot`] with the shapes graph that `graphs` selects.
    pub fn from_snapshot_graphs(snapshot: &Snapshot, graphs: &Graphs) -> Result<Shapes> {
        let view = RdfView::new(snapshot)?;
        Shapes::from_triples(Triples::new(
            view.quads()
                .into_iter()
                .filter(|q| graphs.contains(q.graph()))
                .map(|q| {
                    (
                        Arc::from(q.subject()),
                        Arc::from(q.predicate()),
                        Arc::from(q.object()),
                    )
                }),
        ))
    }

    /// The shapes of the default graph of a dataset (blank nodes keep their labels).
    pub fn from_dataset(dataset: &Dataset) -> Result<Shapes> {
        Shapes::from_dataset_graphs(dataset, &Graphs::default())
    }

    /// [`Shapes::from_dataset`] with the shapes graph that `graphs` selects.
    pub fn from_dataset_graphs(dataset: &Dataset, graphs: &Graphs) -> Result<Shapes> {
        Shapes::from_triples(Triples::new(
            dataset
                .quads()
                .iter()
                .filter(|q| graphs.contains(q.graph().map(rdf::Term::to_node_id).as_deref()))
                .map(|q| {
                    (
                        Arc::from(q.subject().to_node_id()),
                        Arc::from(q.predicate().as_str()),
                        Arc::from(q.object().to_node_id()),
                    )
                }),
        ))
    }

    /// The shapes of a document (its default graph; blank nodes keep the document's labels).
    pub fn parse(text: &str, format: Format, base: Option<&str>) -> Result<Shapes> {
        Shapes::from_dataset(&rdf::parse_dataset(text, format, base)?)
    }

    /// Number of shapes that take part in a validation: those with targets and those they refer
    /// to.
    pub fn shape_count(&self) -> usize {
        self.inner.compiled.shapes.len()
    }

    /// The node IDs of the shapes with targets that are not deactivated, sorted.
    pub fn targeted_shapes(&self) -> Vec<Arc<str>> {
        let c = &self.inner.compiled;
        c.roots
            .iter()
            .map(|&r| c.shapes[r as usize].node.clone())
            .collect()
    }
}

/// One validation result (`sh:ValidationResult`). Results sort by focus node, source shape,
/// constraint component, path, value, severity, messages and source constraint.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ValidationResult {
    focus_node: Arc<str>,
    path: Option<Arc<Path>>,
    value: Option<Arc<str>>,
    source_shape: Arc<str>,
    component: Cow<'static, str>,
    source_constraint: Option<Arc<str>>,
    severity: Arc<str>,
    messages: Arc<[Arc<str>]>,
}

impl ValidationResult {
    /// `sh:focusNode`: the node ID of the focus node.
    pub fn focus_node(&self) -> &str {
        &self.focus_node
    }

    /// `sh:resultPath`: the path of a property shape, the predicate of a triple that `sh:closed`
    /// does not allow, or the IRI that a SPARQL query has as its `?path`; `None` otherwise.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// `sh:value`: the node ID of the value node that caused the result, if any.
    pub fn value(&self) -> Option<&str> {
        self.value.as_deref()
    }

    /// `sh:sourceShape`: the node ID of the shape.
    pub fn source_shape(&self) -> &str {
        &self.source_shape
    }

    /// `sh:sourceConstraintComponent`: the IRI of the constraint component.
    pub fn constraint_component(&self) -> &str {
        &self.component
    }

    /// `sh:sourceConstraint`: the node ID of the SPARQL-based constraint, a value of `sh:sparql`;
    /// `None` for results of other constraints.
    pub fn source_constraint(&self) -> Option<&str> {
        self.source_constraint.as_deref()
    }

    /// `sh:resultSeverity`: the IRI of the shape's severity (`sh:Violation` by default).
    pub fn severity(&self) -> &str {
        &self.severity
    }

    /// `sh:resultMessage`: the node IDs of the shape's `sh:message` literals, or of the message that
    /// a SPARQL query, its constraint or its constraint component has for the result.
    pub fn messages(&self) -> &[Arc<str>] {
        &self.messages
    }
}

impl Ord for ValidationResult {
    fn cmp(&self, other: &Self) -> Ordering {
        (
            &self.focus_node,
            &self.source_shape,
            &self.component,
            &self.path,
            &self.value,
            &self.severity,
            &self.messages,
            &self.source_constraint,
        )
            .cmp(&(
                &other.focus_node,
                &other.source_shape,
                &other.component,
                &other.path,
                &other.value,
                &other.severity,
                &other.messages,
                &other.source_constraint,
            ))
    }
}

impl PartialOrd for ValidationResult {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A validation report: whether the data conforms and the sorted results.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationReport {
    conforms: bool,
    results: Arc<[ValidationResult]>,
}

impl ValidationReport {
    /// `sh:conforms`: whether there are no results, whatever their severity.
    pub fn conforms(&self) -> bool {
        self.conforms
    }

    /// The results, sorted.
    pub fn results(&self) -> &[ValidationResult] {
        &self.results
    }

    /// The report as an RDF graph: a `sh:ValidationReport` blank node with `sh:conforms` and
    /// one `sh:result` per result (with `sh:focusNode`, `sh:resultPath` as SHACL path
    /// syntax, `sh:value`, `sh:sourceShape`, `sh:sourceConstraintComponent`,
    /// `sh:resultSeverity` and `sh:resultMessage`).
    pub fn to_dataset(&self) -> Result<Dataset> {
        report::dataset(self.conforms, &self.results)
    }

    /// The report graph as the root snapshot of a new lineage (see [`rdf::from_dataset`]).
    pub fn to_snapshot(&self, message: &str) -> Result<Snapshot> {
        rdf::from_dataset(&self.to_dataset()?, None, message)
    }
}

/// Counters describing how one [`Validator`] version was produced. For a rebuild after an
/// abandoned update the counters of work add up both.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShaclStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous version and the target (0 for a build).
    pub version_steps: u64,
    /// Triples of the data graph added or removed between the two versions (net).
    pub changed_triples: u64,
    /// (shape, focus node) pairs whose targets or reads the change touches: the candidates
    /// validated again.
    pub affected_focus_nodes: u64,
    /// (shape, focus node) pairs validated: every pair for a build.
    pub validated_focus_nodes: u64,
    /// Results the version has and the previous one had not, as multisets, whether it was
    /// updated or rebuilt (all of them for a build).
    pub inserted_results: u64,
    /// Results the previous version had and this one has not, likewise.
    pub removed_results: u64,
    /// (node, state) pairs visited by the dependency searches.
    pub search_steps: u64,
    /// Work units: adjacency entries examined by validation and searches, plus search steps.
    /// Budgets count these.
    pub work: u64,
    /// Storage nodes of the result map an update copied or allocated; every other node is
    /// shared with the previous version. 0 for builds and rebuilds.
    pub copied_blocks: u64,
}

impl ShaclStats {
    fn new(mode: UpdateMode) -> Self {
        ShaclStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_triples: 0,
            affected_focus_nodes: 0,
            validated_focus_nodes: 0,
            inserted_results: 0,
            removed_results: 0,
            search_steps: 0,
            work: 0,
            copied_blocks: 0,
        }
    }
}

/// The results of one (root shape, focus node) pair, sorted.
type Results = Arc<[ValidationResult]>;

/// The results of the focus nodes of one root shape whose node IDs share a hash.
type Bucket = Arc<[(Arc<str>, Results)]>;

/// The key of a (root shape, focus node) pair: the root's index and the focus node's hash.
fn key(root: usize, focus: &str) -> [u32; 3] {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in focus.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    [root as u32, (h >> 32) as u32, h as u32]
}

/// Results of one version: non-empty result lists by (root shape, focus node).
#[derive(Clone)]
struct Store {
    results: Tree<Bucket>,
    result_count: u64,
    focus_count: u64,
}

impl Store {
    fn get(&self, root: usize, focus: &str) -> Option<&Arc<[ValidationResult]>> {
        let bucket = self.results.get(&key(root, focus))?;
        bucket.iter().find(|(f, _)| &**f == focus).map(|(_, r)| r)
    }

    /// Replaces the results of a pair (`None` or empty to remove them).
    fn set(
        &mut self,
        root: usize,
        focus: &Arc<str>,
        results: Vec<ValidationResult>,
        copies: &mut u64,
    ) {
        let k = key(root, focus);
        let mut entries: Vec<(Arc<str>, Arc<[ValidationResult]>)> = self
            .results
            .get(&k)
            .map(|b| b.iter().filter(|(f, _)| f != focus).cloned().collect())
            .unwrap_or_default();
        if let Some(old) = self.get(root, focus) {
            self.result_count -= old.len() as u64;
        }
        if !results.is_empty() {
            self.result_count += results.len() as u64;
            entries.push((focus.clone(), results.into()));
            entries.sort_by(|a, b| a.0.cmp(&b.0));
        }
        if entries.is_empty() {
            self.results.remove(&k, copies);
        } else {
            self.results.insert(&k, entries.into(), copies);
        }
    }

    /// The results that `self` and the `old` store do not have in common.
    fn churn(&self, old: &Store) -> Churn {
        let mut churn = Churn::default();
        self.results.scan(&[], &mut |k, bucket| {
            for (f, after) in bucket.iter() {
                churn.add(old.get(k[0] as usize, f).map_or(&[], |r| r), after);
            }
            true
        });
        old.results.scan(&[], &mut |k, bucket| {
            for (f, before) in bucket.iter() {
                if self.get(k[0] as usize, f).is_none() {
                    churn.add(before, &[]);
                }
            }
            true
        });
        churn
    }
}

/// The results that two versions do not have in common, collected from the (root shape, focus
/// node) pairs.
#[derive(Default)]
struct Churn {
    gained: Vec<ValidationResult>,
    lost: Vec<ValidationResult>,
}

impl Churn {
    /// Adds the difference of two sorted multisets; returns whether there is one.
    fn add(&mut self, before: &[ValidationResult], after: &[ValidationResult]) -> bool {
        let known = self.gained.len() + self.lost.len();
        let (mut i, mut j) = (0, 0);
        while i < before.len() || j < after.len() {
            let order = match (before.get(i), after.get(j)) {
                (Some(b), Some(a)) => b.cmp(a),
                (Some(_), None) => Ordering::Less,
                _ => Ordering::Greater,
            };
            if order == Ordering::Less {
                self.lost.push(before[i].clone());
            } else if order == Ordering::Greater {
                self.gained.push(after[j].clone());
            }
            i += usize::from(order != Ordering::Greater);
            j += usize::from(order != Ordering::Less);
        }
        self.gained.len() + self.lost.len() > known
    }

    /// The numbers of results gained and lost. A result that one pair lost and another one gained
    /// (root shapes can share a property shape) is in both versions, so it counts as neither.
    fn counts(mut self) -> (u64, u64) {
        self.gained.sort();
        self.lost.sort();
        let mut net = Churn::default();
        net.add(&self.lost, &self.gained);
        (net.gained.len() as u64, net.lost.len() as u64)
    }
}

/// A fresh validation of `snapshot`: the store and the work.
fn fresh(shapes: &Shapes, snapshot: &Snapshot, graphs: &Graphs) -> Result<(Store, u64)> {
    RdfView::new(snapshot)?;
    let c = &shapes.inner.compiled;
    let mut ev = Eval::new(c, Data::new(snapshot, graphs));
    let mut entries: Vec<([u32; 3], Arc<str>, Results)> = Vec::new();
    let mut focus_count = 0u64;
    let mut result_count = 0u64;
    for (i, &root) in c.roots.iter().enumerate() {
        for f in ev.focus_nodes(root) {
            focus_count += 1;
            let mut results = ev.validate(root, &f);
            if let Some(e) = ev.error.take() {
                return Err(e);
            }
            if !results.is_empty() {
                results.sort();
                result_count += results.len() as u64;
                entries.push((key(i, &f), f, results.into()));
            }
        }
    }
    entries.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let mut keys: Vec<u32> = Vec::new();
    let mut buckets: Vec<Bucket> = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        let mut j = i;
        while j < entries.len() && entries[j].0 == entries[i].0 {
            j += 1;
        }
        keys.extend_from_slice(&entries[i].0);
        buckets.push(
            entries[i..j]
                .iter()
                .map(|(_, f, r)| (f.clone(), r.clone()))
                .collect(),
        );
        i = j;
    }
    let store = Store {
        results: Tree::from_sorted(3, &keys, buckets),
        result_count,
        focus_count,
    };
    Ok((store, ev.work))
}

/// A triple of the data graph that changed between two versions.
struct Change {
    s: Arc<str>,
    p: Arc<str>,
    o: Arc<str>,
}

/// The triples of the data graph added or removed from `old` to `new` (net), sorted. Only the
/// edges the commits touched are compared.
fn changed_triples(
    old: &Snapshot,
    new: &Snapshot,
    path: &[&VersionMeta],
    graphs: &Graphs,
) -> Vec<Change> {
    let composed = compose_all(path);
    let mut edges: BTreeSet<(Handle, Handle)> = BTreeSet::new();
    for (k, (b, a)) in &composed.edges {
        if b != a {
            edges.insert(*k);
        }
    }
    for ((k, _), (b, a)) in &composed.edge_attrs {
        if b != a {
            edges.insert(*k);
        }
    }
    let names = new.names();
    let (before, after) = (Data::new(old, graphs), Data::new(new, graphs));
    let mut out = Vec::new();
    for (u, v) in edges {
        let was = before.predicates_between(u, v);
        let is = after.predicates_between(u, v);
        for p in was.iter().filter(|p| is.binary_search(p).is_err()) {
            out.push(Change {
                s: names.arc(u),
                p: p.clone(),
                o: names.arc(v),
            });
        }
        for p in is.iter().filter(|p| was.binary_search(p).is_err()) {
            out.push(Change {
                s: names.arc(u),
                p: p.clone(),
                o: names.arc(v),
            });
        }
    }
    out.sort_by(|a, b| (&a.s, &a.p, &a.o).cmp(&(&b.s, &b.p, &b.o)));
    out
}

/// The first commit on the way that removes a triple the shapes read (the conservative policy
/// rebuilds after such removals), described for the rebuild reason.
fn first_removal(
    c: &Compiled,
    target: &Snapshot,
    path: &[&VersionMeta],
    graphs: &Graphs,
) -> Option<String> {
    let names = target.names();
    for meta in path {
        for ch in meta.delta.edge_attrs().iter() {
            if ch.before.is_none() || ch.after.is_some() {
                continue;
            }
            let Some(p) = graphs.predicate_of(&ch.key) else {
                continue;
            };
            if c.closed || c.predicates.contains(p) {
                let term = |id: &str| {
                    crate::rdf::Term::from_node_id(id)
                        .map_or_else(|_| id.to_string(), |t| t.to_ntriples())
                };
                return Some(format!(
                    "triple {} <{p}> {} removed in version {} (the conservative policy \
                     rebuilds after removals the shapes read)",
                    term(names.get(ch.u)),
                    term(names.get(ch.v)),
                    meta.id()
                ));
            }
        }
    }
    None
}

/// Updates rebuild once their work exceeds half the work of the last full validation, or this
/// much.
const MIN_BUDGET: u64 = 4096;

struct Inner {
    shapes: Shapes,
    snapshot: Snapshot,
    policy: UpdatePolicy,
    graphs: Graphs,
    store: Store,
    stats: ShaclStats,
    /// Work of the last full validation in this index's history (the update budget is half).
    fresh_work: u64,
    sorted: OnceLock<Arc<[ValidationResult]>>,
}

/// The SHACL validation of one version, kept current with [`Validator::at`]. Immutable;
/// cloning is `O(1)`.
#[derive(Clone)]
pub struct Validator {
    inner: Arc<Inner>,
}

impl fmt::Debug for Validator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Validator")
            .field("version_id", &self.version_id())
            .field("conforms", &self.conforms())
            .field("results", &self.result_count())
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.policy)
            .finish()
    }
}

impl Validator {
    /// Validates the default graph of `snapshot` (a directed multigraph that holds RDF) against
    /// `shapes`, with the conservative policy.
    pub fn build(snapshot: &Snapshot, shapes: &Shapes) -> Result<Validator> {
        Validator::build_with(snapshot, shapes, UpdatePolicy::Conservative, None)
    }

    /// [`Validator::build`] with an update policy and a data graph: `graph` is the node ID of a
    /// named graph, `None` for the default graph. `InvalidArgument` unless it is an IRI or a
    /// blank node.
    pub fn build_with(
        snapshot: &Snapshot,
        shapes: &Shapes,
        policy: UpdatePolicy,
        graph: Option<&str>,
    ) -> Result<Validator> {
        Validator::build_on(snapshot, &Graphs::union([graph])?, shapes, policy)
    }

    /// Validates the data graph that `graphs` selects in `snapshot`. A graph that the snapshot
    /// does not hold is empty, and [`Validator::at`] follows what later versions put into it.
    pub fn build_on(
        snapshot: &Snapshot,
        graphs: &Graphs,
        shapes: &Shapes,
        policy: UpdatePolicy,
    ) -> Result<Validator> {
        let (store, work) = fresh(shapes, snapshot, graphs)?;
        let mut stats = ShaclStats::new(UpdateMode::Build);
        stats.validated_focus_nodes = store.focus_count;
        stats.inserted_results = store.result_count;
        stats.work = work;
        Ok(Validator {
            inner: Arc::new(Inner {
                shapes: shapes.clone(),
                snapshot: snapshot.clone(),
                policy,
                graphs: graphs.clone(),
                store,
                stats,
                fresh_work: work,
                sorted: OnceLock::new(),
            }),
        })
    }

    fn derive(
        &self,
        snapshot: &Snapshot,
        store: Store,
        stats: ShaclStats,
        fresh_work: u64,
    ) -> Validator {
        let inner = &self.inner;
        Validator {
            inner: Arc::new(Inner {
                shapes: inner.shapes.clone(),
                snapshot: snapshot.clone(),
                policy: inner.policy,
                graphs: inner.graphs.clone(),
                store,
                stats,
                fresh_work,
                sorted: OnceLock::new(),
            }),
        }
    }

    fn rebuild(
        &self,
        target: &Snapshot,
        mut stats: ShaclStats,
        reason: String,
    ) -> Result<Validator> {
        let (store, work) = fresh(&self.inner.shapes, target, &self.inner.graphs)?;
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        stats.validated_focus_nodes += store.focus_count;
        (stats.inserted_results, stats.removed_results) = store.churn(&self.inner.store).counts();
        stats.work += work;
        stats.copied_blocks = 0;
        Ok(self.derive(target, store, stats, work))
    }

    /// The validation of `target`: the same version (a clone) or a strict descendant in the
    /// same lineage (`UnrelatedLineage` / `NotDescendant` otherwise; the index is unchanged).
    ///
    /// * `Conservative` (default): incremental unless a commit on the way removes a triple
    ///   the shapes read (any triple if a shape is closed or a query reads every predicate) from a
    ///   graph of the data graph; then a rebuild with the reason.
    /// * `Dynamic`: insertions and removals are incremental (net changes between the versions).
    ///
    /// An update validates again the (shape, focus node) pairs whose targets or reads a
    /// changed triple touches, in either version. It rebuilds with the reason when
    /// `rdfs:subClassOf` changes alter the subclasses of a class the shapes use, or when its
    /// work exceeds half the work of the last full validation (at least 4,096 units).
    pub fn at(&self, target: &Snapshot) -> Result<Validator> {
        let inner = &self.inner;
        let me = &inner.snapshot;
        if !me.same_lineage(target) {
            return Err(Error::UnrelatedLineage);
        }
        if me.same_version(target) {
            return Ok(self.clone());
        }
        let path =
            descendant_path(me.meta(), target.meta()).ok_or_else(|| Error::NotDescendant {
                from: me.version_id().to_string(),
                to: target.version_id().to_string(),
            })?;
        let c = &inner.shapes.inner.compiled;
        let ix = &inner.shapes.inner.index;
        let graphs = &inner.graphs;
        let mut stats = ShaclStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        let changes = changed_triples(me, target, &path, graphs);
        stats.changed_triples = changes.len() as u64;
        if inner.policy == UpdatePolicy::Conservative
            && let Some(reason) = first_removal(c, target, &path, graphs)
        {
            return self.rebuild(target, stats, reason);
        }
        let mut old = Eval::new(c, Data::new(me, graphs));
        let mut new = Eval::new(c, Data::new(target, graphs));
        if !c.classes.is_empty() && changes.iter().any(|ch| &*ch.p == vocab::RDFS_SUB_CLASS_OF) {
            for class in &c.classes {
                if old.subclasses(class) != new.subclasses(class) {
                    stats.work = old.work + new.work;
                    let reason = format!(
                        "rdfs:subClassOf triples changed the subclasses of <{class}>, whose \
                         instances the shapes use"
                    );
                    return self.rebuild(target, stats, reason);
                }
            }
        }
        let budget = (inner.fresh_work / 2).max(MIN_BUDGET);
        let over_budget = || {
            format!(
                "the update's work exceeded its budget of {budget} units (half the work of the \
                 last full validation, at least {MIN_BUDGET})"
            )
        };
        // Candidates: focus nodes whose membership in a target may change, and those whose
        // validation reads a changed triple in either version. Searching the target version
        // finds the latter: the first changed triple on a focus node's walk to a changed
        // triple in the old version is itself a seed that the node reaches over unchanged
        // triples (see `deps`).
        let mut found = deps::Found::default();
        let mut seeds = Vec::new();
        let mut everywhere: BTreeSet<usize> = BTreeSet::new();
        for ch in &changes {
            ix.seeds(&ch.s, &ch.p, &ch.o, &mut seeds);
            everywhere.extend(ix.roots_reading(&ch.s, &ch.p, &ch.o));
            for (i, &root) in c.roots.iter().enumerate() {
                let t = &c.shapes[root as usize].targets;
                if &*ch.p == RDF_TYPE && !t.classes.is_empty() || t.subjects_of.contains(&ch.p) {
                    found.pairs.insert((i, ch.s.clone()));
                }
                if t.objects_of.contains(&ch.p) {
                    found.pairs.insert((i, ch.o.clone()));
                }
            }
        }
        // A query may read a changed triple from every focus node.
        for i in everywhere {
            let nodes = new.focus_nodes(c.roots[i]);
            found.pairs.extend(nodes.into_iter().map(|f| (i, f)));
        }
        let mut search = 0;
        let limit = budget.saturating_sub(old.work + new.work);
        if !deps::search(ix, &new.data, &seeds, &mut found, &mut search, limit) {
            stats.work = search + old.work + new.work;
            stats.search_steps = found.steps;
            let reason = over_budget();
            return self.rebuild(target, stats, reason);
        }
        stats.search_steps = found.steps;
        stats.affected_focus_nodes = found.pairs.len() as u64;
        let mut store = inner.store.clone();
        let mut churn = Churn::default();
        let mut copies = 0;
        for (i, f) in &found.pairs {
            let root = c.roots[*i];
            let was = old.is_focus(root, f);
            let is = new.is_focus(root, f);
            let mut results = if is {
                stats.validated_focus_nodes += 1;
                new.validate(root, f)
            } else {
                Vec::new()
            };
            if let Some(e) = new.error.take() {
                return Err(e);
            }
            results.sort();
            if churn.add(inner.store.get(*i, f).map_or(&[], |r| r), &results) {
                store.set(*i, f, results, &mut copies);
            }
            store.focus_count = store.focus_count - u64::from(was) + u64::from(is);
            stats.work = search + old.work + new.work;
            if stats.work > budget {
                let reason = over_budget();
                return self.rebuild(target, stats, reason);
            }
        }
        (stats.inserted_results, stats.removed_results) = churn.counts();
        stats.work = search + old.work + new.work;
        stats.copied_blocks = copies;
        Ok(self.derive(target, store, stats, inner.fresh_work))
    }

    /// The same validator with another update policy for future [`Validator::at`] calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Validator {
        let inner = &self.inner;
        Validator {
            inner: Arc::new(Inner {
                shapes: inner.shapes.clone(),
                snapshot: inner.snapshot.clone(),
                policy,
                graphs: inner.graphs.clone(),
                store: inner.store.clone(),
                stats: inner.stats.clone(),
                fresh_work: inner.fresh_work,
                sorted: OnceLock::new(),
            }),
        }
    }

    /// Whether the data graph conforms: there are no results, whatever their severity.
    pub fn conforms(&self) -> bool {
        self.inner.store.result_count == 0
    }

    /// Number of results.
    pub fn result_count(&self) -> usize {
        self.inner.store.result_count as usize
    }

    /// Number of (shape, focus node) pairs validated: every focus node of every shape with
    /// targets.
    pub fn focus_node_count(&self) -> u64 {
        self.inner.store.focus_count
    }

    /// Every result, sorted (computed on first use and kept).
    pub fn results(&self) -> Arc<[ValidationResult]> {
        self.inner
            .sorted
            .get_or_init(|| {
                let mut all: Vec<ValidationResult> = Vec::with_capacity(self.result_count());
                self.inner.store.results.scan(&[], &mut |_, bucket| {
                    for (_, results) in bucket.iter() {
                        all.extend(results.iter().cloned());
                    }
                    true
                });
                all.sort();
                all.into()
            })
            .clone()
    }

    /// The results whose focus node is `focus`, sorted.
    pub fn results_for(&self, focus: &str) -> Vec<ValidationResult> {
        let roots = self.inner.shapes.inner.compiled.roots.len();
        let mut out: Vec<ValidationResult> = (0..roots)
            .filter_map(|i| self.inner.store.get(i, focus))
            .flat_map(|r| r.iter().cloned())
            .collect();
        out.sort();
        out
    }

    /// The validation report.
    pub fn report(&self) -> ValidationReport {
        ValidationReport {
            conforms: self.conforms(),
            results: self.results(),
        }
    }

    /// The shapes.
    pub fn shapes(&self) -> &Shapes {
        &self.inner.shapes
    }

    /// The graphs of the snapshot that make up the data graph.
    pub fn graphs(&self) -> &Graphs {
        &self.inner.graphs
    }

    /// Update policy.
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.policy
    }

    /// Version this validation describes.
    pub fn version_id(&self) -> VersionId {
        self.inner.snapshot.version_id()
    }

    /// Snapshot this validation describes.
    pub fn snapshot(&self) -> &Snapshot {
        &self.inner.snapshot
    }

    /// How this validation was produced.
    pub fn mode(&self) -> UpdateMode {
        self.inner.stats.mode
    }

    /// Work counters of the operation that produced this validation.
    pub fn stats(&self) -> &ShaclStats {
        &self.inner.stats
    }
}

/// Validates the default graph of `data` against `shapes` once.
pub fn validate(data: &Snapshot, shapes: &Shapes) -> Result<ValidationReport> {
    Ok(Validator::build(data, shapes)?.report())
}

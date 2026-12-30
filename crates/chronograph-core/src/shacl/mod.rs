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
//! # Entailments
//!
//! Of an ontology, a validator of asserted triples follows `rdfs:subClassOf` alone, for class
//! targets and `sh:class`, as SHACL says. [`Validator::from_reasoner`] validates everything that a
//! [`Reasoner`] entails: `owl:equivalentClass`, `rdfs:domain`, `owl:inverseOf` and the other
//! constructs of its profile. The results are those of a validation of the snapshot that
//! [`Reasoner::materialize`] makes, but nothing is written: the validator reads the reasoner's
//! persistent relation of triples, and an update starts from the entailments that changed.
//!
//! ```
//! use chronograph_core::datalog::DatalogOptions;
//! use chronograph_core::ontology::{Profile, Reasoner};
//! use chronograph_core::rdf::{self, Format, ParseOptions};
//! use chronograph_core::shacl::{Shapes, Validator};
//! use chronograph_core::{UpdateMode, UpdatePolicy};
//!
//! let shapes = Shapes::parse(r#"
//!     PREFIX : <http://example.org/>
//!     PREFIX sh: <http://www.w3.org/ns/shacl#>
//!     :Named sh:targetClass :Person ; sh:property [ sh:path :name ; sh:minCount 1 ] .
//! "#, Format::Turtle, None)?;
//! let doc = r#"
//!     PREFIX : <http://example.org/>
//!     PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
//!     :teaches rdfs:domain :Person . :ann :teaches :logic .
//! "#;
//! let mut g = chronograph_core::Graph::new_multi(true);
//! rdf::load_into(&mut g, doc, Format::Turtle, &ParseOptions::default())?;
//! let v1 = g.commit("v1");
//! assert!(Validator::build(&v1, &shapes)?.conforms()); // no triple says that ann is a person
//!
//! let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic);
//! let reasoner = Reasoner::build_with(&v1, Profile::Rdfs, options)?;
//! let v = Validator::from_reasoner(&reasoner, &shapes, UpdatePolicy::Dynamic)?;
//! assert_eq!(v.results()[0].focus_node(), "http://example.org/ann");
//!
//! let named = format!("{doc} :ann :name 'Ann' .");
//! rdf::load_into(&mut g, &named, Format::Turtle, &ParseOptions::default())?;
//! let next = v.at(&g.commit("v2"))?; // moves the reasoner as well
//! assert_eq!((next.mode(), next.conforms()), (UpdateMode::Incremental, true));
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
//! `$currentShape` names the shape being checked. `GRAPH $shapesGraph` reads the fixed shapes graph.
//! What the Recommendation does not allow in such a query is an error of the shapes graph, and so
//! are functions with other results for the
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
mod explain;
mod graph;
mod hazards;
mod path;
mod report;
mod shapes;
mod sparql;
mod vocab;

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use crate::cancel;
use crate::datalog::tree::Tree;
use crate::diff::compose_all;
use crate::error::{Error, Result};
use crate::fnv;
use crate::graph::Snapshot;
use crate::once::Once;
use crate::ontology::Reasoner;
use crate::rdf::blank::{Labels, Origin, Shared};
use crate::rdf::check::is_triple;
use crate::rdf::graphs::first_loss;
use crate::rdf::{self, Dataset, Format, Graphs, RDF_TYPE, RdfView};
use crate::spans::{Follow, Moved, QueryHistory, along};
use crate::sssp::{UpdateMode, UpdatePolicy};
use crate::symbols::Handle;
use crate::version::{VersionId, VersionMeta};

use data::{Asserted, Data, Entailed};
use eval::Eval;
use shapes::Compiled;
pub(crate) use sparql::QueriedShapes;

pub use graph::ShapesGraph;
pub use path::Path;

/// The SHACL namespace.
pub const SH: &str = "http://www.w3.org/ns/shacl#";

/// A compiled shapes graph. Cloning is `O(1)`; shapes can be shared by any number of
/// validators and threads.
///
/// A blank node in a constraint (`sh:hasValue`, `sh:in`, the parameters of a component) is a node of
/// the data only if both have it from one dataset: the shapes are those of the validated snapshot, or of
/// a version of its lineage with which it shares the node. The blank nodes of documents, datasets and
/// other snapshots are none of the data, even if their labels are the same.
#[derive(Clone)]
pub struct Shapes {
    inner: Arc<ShapesInner>,
}

struct ShapesInner {
    compiled: Compiled,
    index: deps::Index,
    /// The version that holds the shapes graph, unless it is a document of its own.
    origin: Option<Origin>,
    /// The labels of the blank nodes in the terms that nodes of the data are compared with.
    compared: Labels,
    /// The labels of the blank nodes of imports, which are none of the data.
    foreign: Labels,
    /// The IRIs of imports that were not given, sorted.
    missing: Arc<[Arc<str>]>,
    graph: ShapesGraph,
    definitions: Once<Result<explain::Definitions>>,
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
    /// The shapes of a shapes graph and of all that it imports.
    /// `InvalidArgument` for a shapes graph that is not well-formed (with the reason, and the imports that
    /// are missing) or has a parallel edge that is no triple; every shape is checked, whether or not a
    /// target leads to it.
    pub fn compile(graph: &ShapesGraph) -> Result<Shapes> {
        let graph::Joined {
            triples,
            foreign,
            missing,
        } = graph.join()?;
        let compiled = shapes::compile(&triples).map_err(|e| match e {
            Error::InvalidArgument(why) if !missing.is_empty() => Error::InvalidArgument(format!(
                "{why} (imports that were not given: {})",
                missing.join(", ")
            )),
            e => e,
        })?;
        let index = deps::Index::new(&compiled);
        let compared = compiled.compared();
        Ok(Shapes {
            inner: Arc::new(ShapesInner {
                compiled,
                index,
                origin: graph.origin(),
                compared,
                foreign,
                missing,
                graph: graph.clone(),
                definitions: Once::default(),
            }),
        })
    }

    /// Those of the blank nodes `labels` of the shapes graph that are blank nodes of `s`.
    fn shared(&self, labels: &Labels, s: &Snapshot) -> Shared {
        if labels.is_empty() {
            return Shared::All;
        }
        let foreign = &self.inner.foreign;
        match self.inner.origin.as_ref().map(|o| o.shared_with(s)) {
            None => Shared::Only(Labels::new()),
            Some(Shared::Only(mut there)) => {
                there.retain(|l| labels.contains(l) && !foreign.contains(l));
                Shared::Only(there)
            }
            Some(all) if labels.is_disjoint(foreign) => all,
            Some(_) => Shared::Only(labels.difference(foreign).cloned().collect()),
        }
    }

    /// The shapes of the default graph of a snapshot that holds RDF.
    /// `InvalidArgument` for a shapes graph that is not well-formed (with the reason) or has a parallel
    /// edge that is no triple; every shape is checked, whether or not a target leads to it.
    pub fn from_snapshot(snapshot: &Snapshot) -> Result<Shapes> {
        Shapes::from_snapshot_graphs(snapshot, &Graphs::default())
    }

    /// [`Shapes::from_snapshot`] with the shapes graph that `graphs` selects.
    pub fn from_snapshot_graphs(snapshot: &Snapshot, graphs: &Graphs) -> Result<Shapes> {
        Shapes::compile(&ShapesGraph::from_snapshot(snapshot, graphs)?)
    }

    /// The shapes of the default graph of a dataset. Its blank nodes keep their labels, but none of
    /// them is a node of the data.
    pub fn from_dataset(dataset: &Dataset) -> Result<Shapes> {
        Shapes::from_dataset_graphs(dataset, &Graphs::default())
    }

    /// [`Shapes::from_dataset`] with the shapes graph that `graphs` selects.
    pub fn from_dataset_graphs(dataset: &Dataset, graphs: &Graphs) -> Result<Shapes> {
        Shapes::compile(&ShapesGraph::from_dataset(dataset, graphs))
    }

    /// The shapes of a document (its default graph; blank nodes keep the document's labels).
    pub fn parse(text: &str, format: Format, base: Option<&str>) -> Result<Shapes> {
        Shapes::from_dataset(&rdf::parse_dataset(text, format, base)?)
    }

    /// The shapes graph that these are compiled from, for example to import it into another one. It keeps
    /// the snapshot that it was read from.
    pub fn graph(&self) -> &ShapesGraph {
        &self.inner.graph
    }

    /// The IRIs that the shapes graph or one of its imports names with `owl:imports` and that were not
    /// given (see [`ShapesGraph::with_imports`]), sorted. The shapes lack what is there.
    pub fn missing_imports(&self) -> &[Arc<str>] {
        &self.inner.missing
    }

    /// Number of shapes that take part in a validation: those with targets and those they refer
    /// to.
    pub fn shape_count(&self) -> usize {
        self.inner.compiled.shapes.len()
    }

    /// Whether both were compiled to the same shapes, with the same node IDs (from one shapes
    /// graph, or from two that differ in other triples only).
    fn same_as(&self, other: &Shapes) -> bool {
        let (a, b) = (&self.inner.compiled, &other.inner.compiled);
        (&a.shapes, &a.roots, &a.graph) == (&b.shapes, &b.roots, &b.graph)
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
    /// The value with [`sparql::MARK`] before the labels of the blank nodes in it that are not of the
    /// data but of the shapes graph, if there are any.
    marked: Option<Arc<str>>,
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

    /// `sh:value`: the node ID of the value node that caused the result, if any. (A query can also
    /// return a parameter of its constraint component. Then a blank node in it has the label that it
    /// has in the shapes graph.)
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
            (&self.value, &self.marked),
            &self.severity,
            &self.messages,
            &self.source_constraint,
        )
            .cmp(&(
                &other.focus_node,
                &other.source_shape,
                &other.component,
                &other.path,
                (&other.value, &other.marked),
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
    /// See [`Inner::apart`].
    apart: Arc<Labels>,
    /// What explains the results, if somebody asked for that.
    details: Option<Arc<explain::Details>>,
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

    /// The report as an RDF graph: a `sh:ValidationReport` blank node with `sh:conforms`,
    /// `sh:shapesGraphWellFormed` (always true, because shapes are checked when they are compiled) and
    /// one `sh:result` per result (with `sh:focusNode`, `sh:resultPath` as SHACL path
    /// syntax, `sh:value`, `sh:sourceShape`, `sh:sourceConstraintComponent`,
    /// `sh:resultSeverity` and `sh:resultMessage`, and `sh:detail` in a report of
    /// [`Validator::report_with_details`]). A blank node of the shapes graph gets a new label
    /// if another one of the data has its label in the results.
    pub fn to_dataset(&self) -> Result<Dataset> {
        let details = self.details.as_deref();
        report::dataset(self.conforms, &self.results, &self.apart, details)
    }

    /// The report graph as the root snapshot of a new lineage (see [`rdf::from_dataset`]).
    pub fn to_snapshot(&self, message: &str) -> Result<Snapshot> {
        rdf::from_dataset(&self.to_dataset()?, None, message)
    }
}

/// The results that appeared and disappeared between two versions of a validation, as a multiset
/// difference (see [`Validator::changes`]), both sorted.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ValidationChanges {
    /// The version the changes lead to.
    pub version_id: VersionId,
    /// Results of the newer version that the older one lacks: violations that are new.
    pub added: Vec<ValidationResult>,
    /// Results of the older version that the newer one lacks: violations that are resolved.
    pub removed: Vec<ValidationResult>,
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
    /// Triples of the data graph, or entailed triples, added or removed between the two versions
    /// (net).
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
    /// Work units: adjacency entries (or facts of a reasoner) examined by validation and searches,
    /// plus search steps; for queries every evaluation and every triple that a pattern matched until
    /// the answer was known.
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
    let h = fnv::extend(fnv::EMPTY, focus.as_bytes());
    [root as u32, (h >> 32) as u32, h as u32]
}

/// Results of one version: non-empty result lists by (root shape, focus node).
#[derive(Clone)]
struct Store {
    results: Tree<Bucket>,
    result_count: u64,
    /// The number of results of each severity that one has.
    severities: BTreeMap<Arc<str>, u64>,
    focus_count: u64,
    /// The number of focus nodes of each root shape.
    focus_counts: Vec<u64>,
    /// The blank nodes of [`ShapesInner::compared`] that are blank nodes of this version.
    shared: Shared,
}

fn count_severities(counts: &mut BTreeMap<Arc<str>, u64>, results: &[ValidationResult]) {
    for r in results {
        match counts.get_mut(&r.severity) {
            Some(n) => *n += 1,
            None => {
                counts.insert(r.severity.clone(), 1);
            }
        }
    }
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
        count_severities(&mut self.severities, &results);
        if let Some(old) = self.get(root, focus).cloned() {
            self.result_count -= old.len() as u64;
            for r in old.iter() {
                *self.severities.entry(r.severity.clone()).or_default() -= 1;
            }
            self.severities.retain(|_, n| *n > 0);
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

    /// The results that this store and the `old` one, both of the same shapes, do not have in
    /// common. Reads the parts of the two trees that they do not share.
    fn churn(&self, old: &Store) -> Churn {
        fn of<'a>(bucket: Option<&'a Bucket>, focus: &str) -> &'a [ValidationResult] {
            let mut pairs = bucket.into_iter().flat_map(|b| b.iter());
            pairs.find(|(f, _)| &**f == focus).map_or(&[], |(_, r)| r)
        }
        let mut churn = Churn::default();
        old.results.diff(&self.results, |_, before, after| {
            if let (Some(before), Some(after)) = (before, after)
                && Arc::ptr_eq(before, after)
            {
                return;
            }
            for (f, results) in after.into_iter().flat_map(|b| b.iter()) {
                churn.add(of(before, f), results);
            }
            for (f, results) in before.into_iter().flat_map(|b| b.iter()) {
                if of(after, f).is_empty() {
                    churn.add(results, &[]);
                }
            }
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

    /// The results gained and lost, sorted. A result that one pair lost and another one gained
    /// (root shapes can share a property shape) is in both versions, so it is neither.
    fn net(mut self) -> Churn {
        self.gained.sort();
        self.lost.sort();
        let mut net = Churn::default();
        net.add(&self.lost, &self.gained);
        net
    }

    /// The numbers of results gained and lost.
    fn counts(self) -> (u64, u64) {
        let net = self.net();
        (net.gained.len() as u64, net.lost.len() as u64)
    }
}

/// What a validation reads in one version.
#[derive(Clone)]
enum Source {
    /// The triples of graphs of a snapshot.
    Asserted(Snapshot, Graphs),
    /// What a reasoner entails from the graphs that it reads.
    Entailed(Reasoner),
}

impl Source {
    fn data(&self) -> Data<'_> {
        match self {
            Source::Asserted(s, graphs) => Data::Asserted(Asserted::new(s, graphs)),
            Source::Entailed(r) => Data::Entailed(Entailed::new(r)),
        }
    }

    fn snapshot(&self) -> &Snapshot {
        match self {
            Source::Asserted(s, _) => s,
            Source::Entailed(r) => r.snapshot(),
        }
    }

    fn graphs(&self) -> &Graphs {
        match self {
            Source::Asserted(_, graphs) => graphs,
            Source::Entailed(r) => r.graphs(),
        }
    }

    /// `UnrelatedLineage` or `IndexMismatch` unless both are versions of one data graph.
    fn check_same(&self, other: &Source) -> Result<()> {
        if !self.snapshot().same_lineage(other.snapshot()) {
            return Err(Error::UnrelatedLineage);
        }
        let why = match (self, other) {
            (Source::Entailed(a), Source::Entailed(b)) if a.profile() != b.profile() => {
                "they validate the entailments of different profiles"
            }
            (Source::Entailed(a), Source::Entailed(b)) if a.own_rules() != b.own_rules() => {
                "they validate the entailments of reasoners with different rules of one's own"
            }
            (Source::Entailed(_), Source::Asserted(..))
            | (Source::Asserted(..), Source::Entailed(_)) => {
                "only one of them validates the entailments of a reasoner"
            }
            _ if self.graphs() != other.graphs() => "they validate different graphs",
            _ => return Ok(()),
        };
        Err(Error::IndexMismatch(why.into()))
    }

    /// `InvalidArgument` if the shapes graph requires entailments that this data graph does not have
    /// (section 1.5 of the Recommendation).
    fn check_entailments(&self, c: &Compiled) -> Result<()> {
        let unknown = |regime: &&Arc<str>| &***regime != vocab::RDFS_ENTAILMENT;
        let why = match (self, c.entailments.iter().find(unknown)) {
            (_, Some(regime)) => format!(
                "{regime} (sh:entailment), which is not supported: the profiles of a reasoner give \
                 {} only",
                vocab::RDFS_ENTAILMENT
            ),
            (Source::Asserted(..), None) if !c.entailments.is_empty() => format!(
                "{} (sh:entailment), and a snapshot is validated as it is: validate a reasoner over \
                 it instead (`ontology.reasoner` in Python, `Validator::from_reasoner` in Rust)",
                vocab::RDFS_ENTAILMENT
            ),
            _ => return Ok(()),
        };
        let why = format!("the shapes graph requires the entailment regime {why}");
        Err(Error::InvalidArgument(why))
    }
}

/// A fresh validation of `source`: the store and the work.
fn fresh(shapes: &Shapes, source: &Source, max_solutions: Option<u64>) -> Result<(Store, u64)> {
    RdfView::new(source.snapshot())?;
    let c = &shapes.inner.compiled;
    let shared = shapes.shared(&shapes.inner.compared, source.snapshot());
    let mut ev = Eval::new(c, source.data(), &shared);
    ev.max_solutions = max_solutions;
    let mut entries: Vec<([u32; 3], Arc<str>, Results)> = Vec::new();
    let mut focus_counts = Vec::with_capacity(c.roots.len());
    let mut severities = BTreeMap::new();
    let mut result_count = 0u64;
    for (i, &root) in c.roots.iter().enumerate() {
        let nodes = ev.focus_nodes(root);
        focus_counts.push(nodes.len() as u64);
        for f in nodes {
            let mut results = ev.validate(root, &f);
            if let Some(e) = ev.error.take() {
                return Err(e);
            }
            if !results.is_empty() {
                cancel::stable_sort_by(&mut results, Ord::cmp);
                result_count += results.len() as u64;
                count_severities(&mut severities, &results);
                entries.push((key(i, &f), f, results.into()));
            }
        }
    }
    ev.data.check()?;
    cancel::stable_sort_by(&mut entries, |a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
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
    let work = ev.work;
    let store = Store {
        results: Tree::from_sorted(3, &keys, buckets),
        result_count,
        severities,
        focus_count: focus_counts.iter().sum(),
        focus_counts,
        shared,
    };
    Ok((store, work))
}

/// A triple of the data graph that changed between two versions.
struct Change {
    s: Arc<str>,
    p: Arc<str>,
    o: Arc<str>,
    /// Whether the older version has it.
    gone: bool,
}

/// The nodes between which the commits of a path change parallel edges.
fn changed_edges(path: &[&VersionMeta]) -> BTreeSet<(Handle, Handle)> {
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
    edges
}

/// The triples of the data graph added or removed from `old` to `new` (net), sorted. Only the
/// edges the commits touched are compared.
fn changed_triples(
    old: &Snapshot,
    new: &Snapshot,
    edges: &BTreeSet<(Handle, Handle)>,
    graphs: &Graphs,
) -> Vec<Change> {
    let names = new.names();
    let (before, after) = (Asserted::new(old, graphs), Asserted::new(new, graphs));
    let mut out = Vec::new();
    for &(u, v) in edges {
        cancel::poll();
        let was = before.predicates_between(u, v);
        let is = after.predicates_between(u, v);
        for (here, there, gone) in [(&was, &is, true), (&is, &was, false)] {
            for p in here.iter().filter(|p| there.binary_search(p).is_err()) {
                out.push(Change {
                    s: names.arc(u),
                    p: p.clone(),
                    o: names.arc(v),
                    gone,
                });
            }
        }
    }
    out.sort_by(|a, b| (&a.s, &a.p, &a.o).cmp(&(&b.s, &b.p, &b.o)));
    out
}

/// The entailed triples that only one of two versions has, sorted. Reads the parts of the two
/// relations that the versions do not share.
fn changed_entailments(old: &Reasoner, new: &Reasoner) -> Result<Vec<Change>> {
    let mut out: Vec<Change> = old
        .changed_triples(new)?
        .into_iter()
        .map(|([s, p, o], is_new)| Change {
            s,
            p,
            o,
            gone: !is_new,
        })
        .collect();
    out.sort_by(|a, b| (&a.s, &a.p, &a.o).cmp(&(&b.s, &b.p, &b.o)));
    Ok(out)
}

/// Why the conservative policy rebuilds: a triple that the shapes read went away.
fn removal(s: &str, p: &str, o: &str, how: &str, version: VersionId) -> String {
    let term =
        |id: &str| rdf::Term::from_node_id(id).map_or_else(|_| id.to_string(), |t| t.to_ntriples());
    format!(
        "triple {} <{p}> {} {how} in version {version} (the conservative policy rebuilds after \
         removals the shapes read)",
        term(s),
        term(o)
    )
}

/// The first commit on the way from `old` to `target` that removes a triple the shapes read (the
/// conservative policy rebuilds after such removals) and the smallest such triple, described for the
/// rebuild reason.
fn first_removal(
    c: &Compiled,
    old: &Snapshot,
    target: &Snapshot,
    path: &[&VersionMeta],
    graphs: &Graphs,
) -> Option<String> {
    let names = target.names();
    first_loss(old, path, graphs, |meta, held| {
        let removed = meta.delta.edge_attrs().iter().filter_map(|ch| {
            cancel::poll();
            if ch.before.is_none() || ch.after.is_some() {
                return None;
            }
            let p = graphs.predicate_of(&ch.key)?;
            (c.reads_predicate(p) && !held.keep((ch.u, ch.v), p))
                .then(|| (names.get(ch.u), p, names.get(ch.v)))
        });
        let (s, p, o) = removed.min()?;
        Some(removal(s, p, o, "removed", meta.id()))
    })
}

/// Updates rebuild once the search for the focus nodes to validate takes more than half the work of a
/// full validation, or this much.
const MIN_BUDGET: u64 = 4096;

/// Root shapes (indexes into `Compiled::roots`) and focus nodes.
type Pairs = BTreeSet<(usize, Arc<str>)>;

#[derive(Clone)]
struct Inner {
    shapes: Shapes,
    source: Source,
    policy: UpdatePolicy,
    max_solutions: Option<u64>,
    store: Store,
    stats: Arc<ShaclStats>,
    /// The work of the last full validation in this index's history, and the focus nodes it
    /// validated, with those that updates added to it.
    full: (u64, u64),
    /// How many [`hazards`] the data graph has for the queries: counted for the first update and then
    /// from the changes.
    hazards: Once<u64>,
    sorted: Once<Arc<[ValidationResult]>>,
    /// The labels that stand for two blank nodes in the results, one of the data and one of the
    /// shapes graph (computed on first use and kept).
    apart: Once<Arc<Labels>>,
    /// As [`Store::shared`], for every shape instead of those that targets lead to.
    shared_by_all: Once<Shared>,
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
    /// `shapes`, with the conservative policy. `InvalidArgument` if the shapes read a parallel edge
    /// that is no triple (see [`crate::rdf`]), or if they require entailments (`sh:entailment`), which
    /// only [`Validator::from_reasoner`] has.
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
        Validator::build_on_with_limit(snapshot, graphs, shapes, policy, None)
    }

    /// [`Validator::build_on`] with a bound on the solutions any step of each SPARQL query
    /// may produce, also on updates (see [`crate::sparql::QueryOptions::max_solutions`]).
    /// Exceeding the bound returns `LimitExceeded` with the name of the shape.
    pub fn build_on_with_limit(
        snapshot: &Snapshot,
        graphs: &Graphs,
        shapes: &Shapes,
        policy: UpdatePolicy,
        max_solutions: Option<u64>,
    ) -> Result<Validator> {
        let source = Source::Asserted(snapshot.clone(), graphs.clone());
        Validator::build_from(source, shapes, policy, max_solutions)
    }

    /// Validates what `reasoner` entails: the RDF triples of [`Reasoner::triples`], asserted ones
    /// included. The results equal a validation of the snapshot that [`Reasoner::materialize`]
    /// makes, which is not made: the validator keeps the reasoner (`O(1)`) and reads its triples.
    ///
    /// [`Validator::at`] moves the reasoner along, and [`Validator::at_reasoner`] takes one that has
    /// moved already. The reasoner keeps its own policy; `policy` says how the validator follows the
    /// entailments. A closed shape sees every entailment, for example `x owl:sameAs x` under OWL 2
    /// RL.
    ///
    /// Shapes that require the entailment regime `http://www.w3.org/ns/entailment/RDFS`
    /// (`sh:entailment`) are accepted under every profile, and those that require another one refused
    /// (`InvalidArgument`): OWL 2 RL is only a part of the regimes of OWL.
    pub fn from_reasoner(
        reasoner: &Reasoner,
        shapes: &Shapes,
        policy: UpdatePolicy,
    ) -> Result<Validator> {
        Validator::from_reasoner_with_limit(reasoner, shapes, policy, None)
    }

    /// [`Validator::from_reasoner`] with the SPARQL limit of [`Validator::build_on_with_limit`].
    pub fn from_reasoner_with_limit(
        reasoner: &Reasoner,
        shapes: &Shapes,
        policy: UpdatePolicy,
        max_solutions: Option<u64>,
    ) -> Result<Validator> {
        Validator::build_from(
            Source::Entailed(reasoner.clone()),
            shapes,
            policy,
            max_solutions,
        )
    }

    fn build_from(
        source: Source,
        shapes: &Shapes,
        policy: UpdatePolicy,
        max_solutions: Option<u64>,
    ) -> Result<Validator> {
        source.check_entailments(&shapes.inner.compiled)?;
        let (store, work) = fresh(shapes, &source, max_solutions)?;
        let mut stats = ShaclStats::new(UpdateMode::Build);
        stats.validated_focus_nodes = store.focus_count;
        stats.inserted_results = store.result_count;
        stats.work = work;
        let full = (work, store.focus_count);
        Ok(Validator {
            inner: Arc::new(Inner {
                shapes: shapes.clone(),
                source,
                policy,
                max_solutions,
                store,
                stats: Arc::new(stats),
                full,
                hazards: Once::default(),
                sorted: Once::default(),
                apart: Once::default(),
                shared_by_all: Once::default(),
            }),
        })
    }

    fn derive(
        &self,
        source: Source,
        store: Store,
        stats: ShaclStats,
        full: (u64, u64),
    ) -> Validator {
        let inner = &self.inner;
        Validator {
            inner: Arc::new(Inner {
                shapes: inner.shapes.clone(),
                source,
                policy: inner.policy,
                max_solutions: inner.max_solutions,
                store,
                stats: Arc::new(stats),
                full,
                hazards: Once::default(),
                sorted: Once::default(),
                apart: Once::default(),
                shared_by_all: Once::default(),
            }),
        }
    }

    fn rebuild(&self, target: Source, mut stats: ShaclStats, reason: String) -> Result<Validator> {
        let (store, work) = fresh(&self.inner.shapes, &target, self.inner.max_solutions)?;
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        stats.validated_focus_nodes += store.focus_count;
        (stats.inserted_results, stats.removed_results) = store.churn(&self.inner.store).counts();
        stats.work += work;
        stats.copied_blocks = 0;
        let full = (work, store.focus_count);
        Ok(self.derive(target, store, stats, full))
    }

    /// The validation of `target`: the same version (a clone) or a strict descendant in the
    /// same lineage (`UnrelatedLineage` / `NotDescendant` otherwise; the index is unchanged). It fails
    /// if a new validation of `target` does.
    ///
    /// * `Conservative` (default): incremental unless a commit on the way removes a triple
    ///   the shapes read (any triple if a shape is closed or a query reads every predicate) from the
    ///   data graph; then a rebuild with the reason. In a union of graphs a triple is removed when the
    ///   last one of them loses it.
    /// * `Dynamic`: insertions and removals are incremental (net changes between the versions).
    ///
    /// An update validates again the (shape, focus node) pairs whose targets or reads a
    /// changed triple touches, in either version. With `max_solutions`, it also checks every
    /// focus node whose validation can run a query: even intermediate rows that never join
    /// with that node can exceed the limit. It rebuilds with the reason when
    /// `rdfs:subClassOf` changes alter the subclasses of a class the shapes use or lead from a class
    /// to an edge that is no triple, when a merge or
    /// another branch changes which blank nodes of the constraints the data shares, when a query can
    /// fail on the data (it may read an edge that is no triple, or make a triple term that is nested
    /// too deep), or when the search for those pairs takes more than half the work of a full
    /// validation of this version (at least 4,096 units). Validating the pairs is no reason to stop,
    /// however many they are: a full validation does that as well.
    ///
    /// A validator of a reasoner's entailments moves its reasoner with [`Reasoner::at`] and
    /// follows it as [`Validator::at_reasoner`] says.
    pub fn at(&self, target: &Snapshot) -> Result<Validator> {
        self.follow(match &self.inner.source {
            Source::Asserted(_, graphs) => Source::Asserted(target.clone(), graphs.clone()),
            Source::Entailed(reasoner) => Source::Entailed(reasoner.at(target)?),
        })
    }

    /// The validation of what `target` entails, for a validator made by
    /// [`Validator::from_reasoner`]: `target` is a reasoner with the same profile and rules over the same
    /// graphs (`IndexMismatch` otherwise, also if this validator reads no reasoner) at the same
    /// version or a strict descendant (`UnrelatedLineage` / `NotDescendant` otherwise).
    ///
    /// The update starts from the entailed triples that only one of the two versions has, whether
    /// the reasoner was updated or rebuilt between them, and goes on as in [`Validator::at`]. The
    /// conservative policy rebuilds if a triple that the shapes read is not entailed any more. A
    /// change of the class hierarchy needs no rebuild, because the types that it gives or takes are
    /// among those triples.
    pub fn at_reasoner(&self, target: &Reasoner) -> Result<Validator> {
        self.follow(Source::Entailed(target.clone()))
    }

    fn follow(&self, target: Source) -> Result<Validator> {
        let inner = &self.inner;
        inner.source.check_same(&target)?;
        let (me, to) = (inner.source.snapshot(), &target.snapshot().clone());
        let Some(path) = me.path_to(to)? else {
            return Ok(match target {
                Source::Asserted(..) => self.clone(),
                // The reasoner may have another policy than the one before.
                Source::Entailed(_) => Validator {
                    inner: Arc::new(Inner {
                        source: target,
                        ..(**inner).clone()
                    }),
                },
            });
        };
        let edges = changed_edges(&path);
        let hazards = inner.shapes.inner.compiled.hazards.as_ref().map(|queries| {
            let graphs = target.graphs();
            let before = *inner.hazards.get_or_init(|| queries.count(me, graphs));
            queries.follow(before, [me, to], &edges, graphs)
        });
        let next = self.follow_path(target, &path, &edges, hazards)?;
        if let Some(hazards) = hazards {
            next.inner.hazards.get_or_init(|| hazards);
        }
        Ok(next)
    }

    /// [`Validator::follow`] along `path`, which changes `edges`, to a version with so many `hazards` if
    /// there are queries.
    fn follow_path(
        &self,
        target: Source,
        path: &[&VersionMeta],
        edges: &BTreeSet<(Handle, Handle)>,
        hazards: Option<u64>,
    ) -> Result<Validator> {
        let inner = &self.inner;
        let (me, to) = (inner.source.snapshot(), target.snapshot());
        let c = &inner.shapes.inner.compiled;
        let mut stats = ShaclStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        let changes = match (&inner.source, &target) {
            (Source::Entailed(a), Source::Entailed(b)) => changed_entailments(a, b)?,
            _ => changed_triples(me, to, edges, target.graphs()),
        };
        stats.changed_triples = changes.len() as u64;
        let shared = &inner.store.shared;
        let mut old = Eval::new(c, inner.source.data(), shared);
        let mut new = Eval::new(c, target.data(), shared);
        new.max_solutions = inner.max_solutions;
        let versions = [&mut old, &mut new];
        if let Some(reason) =
            self.reason_to_rebuild(&target, path, &changes, hazards, versions, &mut stats)
        {
            return self.rebuild(target, stats, reason);
        }
        let versions = [&mut old, &mut new];
        let (pairs, search) = match self.candidates(&target, &changes, versions, &mut stats) {
            Ok(found) => found,
            Err(reason) => return self.rebuild(target, stats, reason),
        };
        let versions = [&mut old, &mut new];
        let (store, full) = self.validate_pairs(&pairs, versions, &mut stats)?;
        if let Err(e) = new.data.check() {
            // The error is that of a full validation, which reads this edge too.
            return self.rebuild(target, stats, e.to_string());
        }
        stats.work = search + old.work + new.work;
        Ok(self.derive(target, store, stats, full))
    }

    /// Why an update along `path` has to start afresh, as far as that can be said before its
    /// candidates are searched. Work that was done to find out is in `stats` then.
    fn reason_to_rebuild(
        &self,
        target: &Source,
        path: &[&VersionMeta],
        changes: &[Change],
        hazards: Option<u64>,
        [old, new]: [&mut Eval<'_, '_>; 2],
        stats: &mut ShaclStats,
    ) -> Option<String> {
        let inner = &self.inner;
        let (me, to) = (inner.source.snapshot(), target.snapshot());
        let c = &inner.shapes.inner.compiled;
        if inner.policy == UpdatePolicy::Conservative {
            let reason = match target {
                Source::Asserted(_, graphs) => first_removal(c, me, to, path, graphs),
                Source::Entailed(_) => {
                    let gone = changes
                        .iter()
                        .find(|ch| ch.gone && c.reads_predicate(&ch.p));
                    let how = "is not entailed any more";
                    gone.map(|ch| removal(&ch.s, &ch.p, &ch.o, how, to.version_id()))
                }
            };
            if reason.is_some() {
                return reason;
            }
        }
        let shared = &inner.store.shared;
        let still = |o: &Origin| o.holds_after(shared, me, path);
        let compared = &inner.shapes.inner.compared;
        if !compared.is_empty()
            && !inner.shapes.inner.origin.as_ref().is_none_or(still)
            && inner.shapes.shared(compared, to) != *shared
        {
            return Some("the data has other blank nodes of the shapes graph than before".into());
        }
        if let (Some(queries), Some(n @ 1..)) = (&c.hazards, hazards) {
            return Some(queries.reason(n));
        }
        if !c.classes.is_empty() && changes.iter().any(|ch| &*ch.p == vocab::RDFS_SUBCLASS_OF) {
            for class in &c.classes {
                if old.subclasses(class) != new.subclasses(class) {
                    stats.work = old.work + new.work;
                    return Some(format!(
                        "rdfs:subClassOf triples changed the subclasses of <{class}>, whose \
                         instances the shapes use"
                    ));
                }
            }
            // Whether a node is an instance is found out upwards from its types. Such a walk can now
            // come to an edge that is no triple, and only a full validation says whether one does.
            // (What a reasoner entails needs no walk, and it has checked the edges.)
            if let Source::Asserted(..) = target {
                let sub = |ch: &&Change| !ch.gone && &*ch.p == vocab::RDFS_SUBCLASS_OF;
                new.above(changes.iter().filter(sub).map(|ch| ch.s.clone()));
                if let Some(e) = new.data.check().err() {
                    stats.work = old.work + new.work;
                    return Some(e.to_string());
                }
            }
        }
        None
    }

    /// The (root index, focus node) pairs that `changes` can affect, and the work of the search for
    /// them; or why the update has to start afresh.
    fn candidates(
        &self,
        target: &Source,
        changes: &[Change],
        [old, new]: [&mut Eval<'_, '_>; 2],
        stats: &mut ShaclStats,
    ) -> std::result::Result<(Pairs, u64), String> {
        let inner = &self.inner;
        let c = &inner.shapes.inner.compiled;
        let ix = &inner.shapes.inner.index;
        // Entailed types are closed under `rdfs:subClassOf`: a node is an instance of the classes
        // that it has as types, and of no others.
        let closed = matches!(target, Source::Entailed(_));
        // Candidates: focus nodes whose membership in a target may change, and those whose
        // validation reads a changed triple in either version. Searching the target version
        // finds the latter: the first changed triple on a focus node's walk to a changed
        // triple in the old version is itself a seed that the node reaches over unchanged
        // triples (see `deps`).
        let mut found = deps::Found::default();
        let mut seeds = Vec::new();
        let mut everywhere: BTreeSet<usize> = BTreeSet::new();
        for ch in changes {
            cancel::poll();
            // Whether the change can make `s` an instance of one of the classes, or stop it.
            let types = |classes: &[Arc<str>]| {
                &*ch.p == RDF_TYPE
                    && match closed {
                        true => classes.contains(&ch.o),
                        false => !classes.is_empty(),
                    }
            };
            ix.seeds(&ch.s, &ch.p, &ch.o, types(&c.classes), &mut seeds);
            everywhere.extend(ix.roots_reading(&ch.s, &ch.p, &ch.o));
            for (i, &root) in c.roots.iter().enumerate() {
                let t = &c.shapes[root as usize].targets;
                let subject = types(&t.classes) || t.subjects_of.contains(&ch.p);
                let object = t.objects_of.contains(&ch.p);
                if (subject || object) && !ch.gone && !is_triple(&ch.s, &ch.p, &ch.o) {
                    return Err("an edge that is no triple may decide about targets".into());
                }
                if subject {
                    found.pairs.insert((i, ch.s.clone()));
                }
                if object {
                    found.pairs.insert((i, ch.o.clone()));
                }
            }
        }
        // The paths track solutions, not intermediate rows. Even a change outside them can
        // alter the join order and push a step of a bounded query over its limit.
        if inner.max_solutions.is_some() && c.hazards.is_some() {
            for (i, &root) in c.roots.iter().enumerate() {
                if c.shapes[root as usize].can_fail {
                    everywhere.insert(i);
                }
            }
        }
        // A query may read a changed triple from every focus node.
        for i in everywhere {
            let nodes = new.focus_nodes(c.roots[i]);
            found.pairs.extend(nodes.into_iter().map(|f| (i, f)));
        }
        // A full validation of this version, by what the last one took for each focus node.
        let (work, focus) = inner.full;
        let full =
            u128::from(work) * u128::from(inner.store.focus_count) / u128::from(focus.max(1));
        let budget = u64::try_from(full / 2).unwrap_or(u64::MAX).max(MIN_BUDGET);
        let mut search = 0;
        // (The search also comes to edges that no validation reads.)
        let done = deps::search(ix, &target.data(), &seeds, &mut found, &mut search, budget);
        stats.search_steps = found.steps;
        if !done {
            stats.work = search + old.work + new.work;
            return Err(format!(
                "the search for affected focus nodes exceeded its work budget of {budget} units \
                 (half a full validation, at least {MIN_BUDGET})"
            ));
        }
        stats.affected_focus_nodes = found.pairs.len() as u64;
        Ok((found.pairs, search))
    }

    /// Validates `pairs` again. Returns the results of the version and, for [`Inner::full`], what a
    /// full validation takes.
    fn validate_pairs(
        &self,
        pairs: &Pairs,
        [old, new]: [&mut Eval<'_, '_>; 2],
        stats: &mut ShaclStats,
    ) -> Result<(Store, (u64, u64))> {
        let inner = &self.inner;
        let c = &inner.shapes.inner.compiled;
        let (mut work, mut focus) = inner.full;
        let mut store = inner.store.clone();
        let mut churn = Churn::default();
        let mut copies = 0;
        for (i, f) in pairs {
            let root = c.roots[*i];
            let was = old.is_focus(root, f);
            let is = new.is_focus(root, f);
            let before = new.work;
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
            for n in [&mut store.focus_count, &mut store.focus_counts[*i]] {
                *n = *n - u64::from(was) + u64::from(is);
            }
            // A focus node more, for which a full validation would have done the same. So a validator
            // that began without any learns what they take. Only if there are more than have been
            // validated so far, or nodes that come and go would count every time.
            if is && !was && store.focus_count > focus {
                (work, focus) = (work + new.work - before, focus + 1);
            }
        }
        (stats.inserted_results, stats.removed_results) = churn.counts();
        stats.copied_blocks = copies;
        Ok((store, (work, focus)))
    }

    /// The results that appeared (`added`) and disappeared (`removed`) from this version to
    /// `other`, a multiset difference like the results themselves. `other` must validate the same
    /// data graph, or the entailments of the same profile over it, against the same shapes, whose
    /// blank nodes the data shares in the same way (`IndexMismatch` otherwise; policies may differ), in
    /// the same lineage (`UnrelatedLineage`):
    /// any version, sibling or ancestor. Cost: the nodes of the result trees that the two versions
    /// do not share, so it follows the changes between a version and one that [`Validator::at`]
    /// made from it, and the results of both when one of them was rebuilt.
    pub fn changes(&self, other: &Validator) -> Result<ValidationChanges> {
        let (a, b) = (&self.inner, &other.inner);
        a.source.check_same(&b.source)?;
        // Of two shapes graphs with the same terms perhaps only one shares its blank nodes with the
        // data.
        let one = Arc::ptr_eq(&a.shapes.inner, &b.shapes.inner);
        if !(one || a.shapes.same_as(&b.shapes) && a.store.shared == b.store.shared) {
            return Err(Error::IndexMismatch(
                "they validate against different shapes".into(),
            ));
        }
        let net = b.store.churn(&a.store).net();
        Ok(ValidationChanges {
            version_id: other.version_id(),
            added: net.gained,
            removed: net.lost,
        })
    }

    /// One [`Validator::changes`] per target, each the previous version or a descendant,
    /// starting at this validator. An error identifies the failing target.
    pub fn timeline(&self, versions: &[Snapshot]) -> Result<Vec<ValidationChanges>> {
        crate::spans::timeline(self, versions, Self::at, Self::changes)
    }

    /// The same validator with another update policy for future [`Validator::at`] calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Validator {
        Validator {
            inner: Arc::new(Inner {
                policy,
                ..(*self.inner).clone()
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

    /// The number of focus nodes of each shape of [`Shapes::targeted_shapes`], in the same order. Zero
    /// means that nothing was validated against the shape: perhaps its target is misspelled.
    pub fn focus_node_counts(&self) -> Vec<(Arc<str>, u64)> {
        let shapes = self.inner.shapes.targeted_shapes().into_iter();
        let counts = self.inner.store.focus_counts.iter().copied();
        shapes.zip(counts).collect()
    }

    /// The number of results of each severity, by its IRI. A severity that no result has is left out.
    pub fn severity_counts(&self) -> &BTreeMap<Arc<str>, u64> {
        &self.inner.store.severities
    }

    /// Every result, sorted (computed on first use and kept).
    pub fn results(&self) -> Arc<[ValidationResult]> {
        self.inner
            .sorted
            .get_or_init(|| {
                let mut all: Vec<ValidationResult> = Vec::with_capacity(self.result_count());
                self.inner.store.results.scan(&[], &mut |_, bucket| {
                    for (_, results) in bucket.iter() {
                        cancel::poll_by(results.len());
                        all.extend(results.iter().cloned());
                    }
                    true
                });
                cancel::stable_sort_by(&mut all, Ord::cmp);
                all.into()
            })
            .clone()
    }

    /// The results whose focus node is `focus`, sorted.
    pub fn results_for(&self, focus: &str) -> Vec<ValidationResult> {
        // The store has the focus nodes of the root shapes, but `sh:property` reports others. The
        // results are sorted by the nodes they name.
        let all = self.results();
        let start = all.partition_point(|r| r.focus_node() < focus);
        let named = all[start..].iter().take_while(|r| r.focus_node() == focus);
        named.cloned().collect()
    }

    /// The validation report.
    pub fn report(&self) -> ValidationReport {
        let inner = &self.inner;
        let results = self.results();
        let apart = inner
            .apart
            .get_or_init(|| Arc::new(self.apart(report::in_both(results.iter()))));
        ValidationReport {
            conforms: self.conforms(),
            results,
            apart: apart.clone(),
            details: None,
        }
    }

    /// Those of the labels `twice`, of the data and of the shapes graph, that stand for two blank nodes.
    fn apart(&self, mut twice: Labels) -> Labels {
        let shared = self.inner.shapes.shared(&twice, self.snapshot());
        twice.retain(|label| !shared.has(label));
        twice
    }

    /// The shapes.
    pub fn shapes(&self) -> &Shapes {
        &self.inner.shapes
    }

    /// The graphs of the snapshot that make up the data graph, or that its entailments follow
    /// from.
    pub fn graphs(&self) -> &Graphs {
        self.inner.source.graphs()
    }

    /// The reasoner whose entailments are validated, at this version; `None` for a validation of
    /// asserted triples.
    pub fn reasoner(&self) -> Option<&Reasoner> {
        match &self.inner.source {
            Source::Asserted(..) => None,
            Source::Entailed(reasoner) => Some(reasoner),
        }
    }

    /// Update policy.
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.policy
    }

    /// Version this validation describes.
    pub fn version_id(&self) -> VersionId {
        self.snapshot().version_id()
    }

    /// Snapshot this validation describes.
    pub fn snapshot(&self) -> &Snapshot {
        self.inner.source.snapshot()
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

/// Spans of validation results from `since` (or the root) through `snapshot` along
/// its parent line. Each occurrence of a repeated result has its own span. The other
/// arguments are those of [`Validator::build_on_with_limit`].
pub fn history(
    snapshot: &Snapshot,
    graphs: &Graphs,
    shapes: &Shapes,
    policy: UpdatePolicy,
    max_solutions: Option<u64>,
    since: Option<VersionId>,
) -> Result<QueryHistory<ValidationResult>> {
    along(snapshot, since, |first| {
        Validator::build_on_with_limit(first, graphs, shapes, policy, max_solutions)
    })
}

/// [`history`] of the validation of what a reasoner entails, through the version of `reasoner`: each
/// version is validated with what follows there from its graphs, with its profile and rules. The
/// reasoner keeps its policy and its limits, and `policy` is that of the validator, as in
/// [`Validator::from_reasoner_with_limit`].
pub fn history_of_reasoner(
    reasoner: &Reasoner,
    shapes: &Shapes,
    policy: UpdatePolicy,
    max_solutions: Option<u64>,
    since: Option<VersionId>,
) -> Result<QueryHistory<ValidationResult>> {
    along(reasoner.snapshot(), since, |first| {
        let first = reasoner.build_like(first)?;
        Validator::from_reasoner_with_limit(&first, shapes, policy, max_solutions)
    })
}

impl Follow for Validator {
    type Row = ValidationResult;
    type Key = ValidationResult;

    fn key(row: &Self::Row) -> Self::Key {
        row.clone()
    }

    fn columns(&self) -> Vec<String> {
        vec!["result".into()]
    }

    fn rows(&self) -> Vec<Self::Row> {
        self.results().to_vec()
    }

    fn next(&self, version: &Snapshot) -> Result<Moved<Self>> {
        let query = self.at(version)?;
        let changes = self.changes(&query)?;
        Ok(Moved {
            query,
            added: changes.added,
            removed: changes.removed,
        })
    }

    fn effort(&self) -> (UpdateMode, Option<&String>, u64) {
        let stats = self.stats();
        (stats.mode, stats.reason.as_ref(), stats.work)
    }
}

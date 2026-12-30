//! Bindings of SHACL validation used by `chronograph.shacl`: compiled shapes and validators. The
//! documented API is the Python module; these classes and functions are its native half.

use chronograph_core as core;
use core::rdf::ParseOptions;
use core::shacl::{Path, ShaclStats, Shapes, ShapesGraph, ValidationResult, Validator};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::cancel::{Compute, list};
use crate::ontology::PyReasoner;
use crate::rdf::{Document, GraphNames, JsonLdRead, graph_names, graphs_arg};
use crate::standing::{History, history, snapshots};
use crate::{IntoPyResult, PySnapshot, arg, cannot_pickle, parse_policy};

/// A shapes graph that is not compiled yet, for ``_shacl_shapes``.
#[pyclass(name = "_ShaclShapesGraph", module = "chronograph._native", frozen)]
pub(crate) struct PyShapesGraph {
    inner: ShapesGraph,
}

#[pymethods]
impl PyShapesGraph {
    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }
}

/// Compiled SHACL shapes (see ``chronograph.shacl.Shapes``).
#[pyclass(name = "_ShaclShapes", module = "chronograph._native", frozen)]
pub(crate) struct PyShapes {
    inner: Shapes,
}

#[pymethods]
impl PyShapes {
    /// Number of shapes compiled.
    #[getter]
    fn shape_count(&self) -> usize {
        self.inner.shape_count()
    }

    /// Node IDs of the shapes with targets, sorted.
    #[getter]
    fn targeted_shapes(&self) -> Vec<String> {
        self.inner
            .targeted_shapes()
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    /// The IRIs of the imports that were not given, sorted.
    #[getter]
    fn missing_imports(&self) -> Vec<String> {
        let missing = self.inner.missing_imports().iter();
        missing.map(|s| s.to_string()).collect()
    }

    /// The shapes graph that was compiled, with the graphs it was given to import.
    #[getter]
    fn graph(&self) -> PyShapesGraph {
        let inner = self.inner.graph().clone();
        PyShapesGraph { inner }
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }
}

/// The graphs `graphs` of a snapshot or of a document read as by `rdf.parse`, as a shapes graph.
#[pyfunction]
#[pyo3(signature = (source, format, base, graphs, ld=None))]
fn _shacl_shapes_graph(
    py: Python<'_>,
    source: &Bound<'_, PyAny>,
    format: Option<&str>,
    base: Option<String>,
    graphs: GraphNames,
    ld: Option<JsonLdRead>,
) -> PyResult<PyShapesGraph> {
    let graphs = graphs_arg(&graphs)?;
    if let Ok(s) = source.cast::<PySnapshot>() {
        let s = s.get().inner.clone();
        let inner = py
            .compute(move || ShapesGraph::from_snapshot(&s, &graphs))
            .py()?;
        return Ok(PyShapesGraph { inner });
    }
    let document = Document::new(py, source, format.unwrap_or("turtle"))?;
    let inner = py
        .compute(move || {
            let options = ParseOptions {
                base: base.clone(),
                ..ParseOptions::default()
            };
            let dataset = document.dataset(&options, ld)?;
            Ok(ShapesGraph::from_document(
                &dataset,
                &graphs,
                base.as_deref(),
            ))
        })?
        .py()?;
    Ok(PyShapesGraph { inner })
}

/// The shapes of a shapes graph and of those of `imports` that it imports.
#[pyfunction]
fn _shacl_shapes(
    py: Python<'_>,
    graph: PyRef<'_, PyShapesGraph>,
    imports: Vec<(String, PyRef<'_, PyShapesGraph>)>,
) -> PyResult<PyShapes> {
    let graph = graph.inner.clone();
    let imports = imports.into_iter().map(|(iri, g)| (iri, g.inner.clone()));
    let imports: Vec<(String, ShapesGraph)> = imports.collect();
    let inner = py
        .compute(move || Shapes::compile(&graph.with_imports(imports)?))
        .py()?;
    Ok(PyShapes { inner })
}

/// `(focus_node, path, value, source_shape, constraint_component, severity, messages,
/// source_constraint)`.
type ResultTuple = (
    String,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
    Vec<String>,
    Option<String>,
);

/// `(version_id, added, removed)`.
type Changes<'py> = (String, Bound<'py, PyList>, Bound<'py, PyList>);

fn changes_tuple(py: Python<'_>, c: core::shacl::ValidationChanges) -> PyResult<Changes<'_>> {
    let tuples = |results: &[ValidationResult]| list(py, results.iter().map(result_tuple));
    Ok((
        c.version_id.to_string(),
        tuples(&c.added)?,
        tuples(&c.removed)?,
    ))
}

/// A predicate path is its IRI, any other path SPARQL property path syntax.
fn path_text(p: &Path) -> String {
    match p.as_predicate() {
        Some(iri) => iri.to_string(),
        None => p.to_string(),
    }
}

fn result_tuple(r: &ValidationResult) -> ResultTuple {
    (
        r.focus_node().to_string(),
        r.path().map(path_text),
        r.value().map(str::to_string),
        r.source_shape().to_string(),
        r.constraint_component().to_string(),
        r.severity().to_string(),
        r.messages().iter().map(|m| m.to_string()).collect(),
        r.source_constraint().map(str::to_string),
    )
}

fn stats_dict<'py>(py: Python<'py>, s: &ShaclStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("mode", s.mode.as_str())?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("version_steps", s.version_steps)?;
    d.set_item("changed_triples", s.changed_triples)?;
    d.set_item("affected_focus_nodes", s.affected_focus_nodes)?;
    d.set_item("validated_focus_nodes", s.validated_focus_nodes)?;
    d.set_item("inserted_results", s.inserted_results)?;
    d.set_item("removed_results", s.removed_results)?;
    d.set_item("search_steps", s.search_steps)?;
    d.set_item("work", s.work)?;
    d.set_item("copied_blocks", s.copied_blocks)?;
    Ok(d)
}

/// The SHACL validation of one version (see ``chronograph.shacl.Validator``).
#[pyclass(name = "_ShaclValidator", module = "chronograph._native", frozen)]
pub(crate) struct PyValidator {
    inner: Validator,
}

#[pymethods]
impl PyValidator {
    #[getter]
    fn conforms(&self) -> bool {
        self.inner.conforms()
    }

    #[getter]
    fn result_count(&self) -> usize {
        self.inner.result_count()
    }

    #[getter]
    fn focus_node_count(&self) -> u64 {
        self.inner.focus_node_count()
    }

    /// The number of focus nodes of each shape with a target.
    #[getter]
    fn focus_node_counts(&self) -> Vec<(String, u64)> {
        let counts = self.inner.focus_node_counts().into_iter();
        counts.map(|(shape, n)| (shape.to_string(), n)).collect()
    }

    /// The number of results of each severity that has some.
    #[getter]
    fn severity_counts(&self) -> Vec<(String, u64)> {
        let counts = self.inner.severity_counts().iter();
        counts
            .map(|(severity, n)| (severity.to_string(), *n))
            .collect()
    }

    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot::from(self.inner.snapshot().clone())
    }

    #[getter]
    fn shapes(&self) -> PyShapes {
        PyShapes {
            inner: self.inner.shapes().clone(),
        }
    }

    #[getter]
    fn graphs(&self) -> GraphNames {
        graph_names(self.inner.graphs())
    }

    /// The reasoner whose entailments are validated, if any.
    #[getter]
    fn reasoner(&self) -> Option<PyReasoner> {
        let inner = self.inner.reasoner()?.clone();
        Some(PyReasoner { inner })
    }

    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        stats_dict(py, self.inner.stats())
    }

    /// Every result as a tuple, sorted.
    fn results<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        let results = py.compute(move || me.results())?;
        list(py, results.iter().map(result_tuple))
    }

    /// The results of one focus node, sorted.
    fn results_for<'py>(&self, py: Python<'py>, node: &str) -> PyResult<Bound<'py, PyList>> {
        let results = py.look_up(self.inner.result_count(), || self.inner.results_for(node))?;
        list(py, results.iter().map(result_tuple))
    }

    /// The results of a node for a shape, sorted.
    fn check<'py>(
        &self,
        py: Python<'py>,
        node: String,
        shape: String,
    ) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        let results = py.compute(move || me.check(&node, &shape)).py()?;
        list(py, results.iter().map(result_tuple))
    }

    /// The results of the shapes inside a constraint that explain a result with these terms, sorted.
    fn explain<'py>(
        &self,
        py: Python<'py>,
        focus_node: String,
        source_shape: String,
        constraint_component: String,
        value: Option<String>,
    ) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        let results = py
            .compute(move || {
                me.explain_failure(
                    &focus_node,
                    &source_shape,
                    &constraint_component,
                    value.as_deref(),
                )
            })
            .py()?;
        list(py, results.iter().map(result_tuple))
    }

    /// The report graph as the root snapshot of a new lineage, with `sh:detail` on request.
    fn report(&self, py: Python<'_>, details: bool) -> PyResult<PySnapshot> {
        let me = self.inner.clone();
        let inner = py
            .compute(move || {
                let report = match details {
                    true => me.report_with_details()?,
                    false => me.report(),
                };
                report.to_snapshot("SHACL validation report")
            })
            .py()?;
        Ok(PySnapshot::from(inner))
    }

    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyValidator> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at(&snap)).py()?;
        Ok(PyValidator { inner })
    }

    fn at_reasoner(&self, py: Python<'_>, target: PyRef<'_, PyReasoner>) -> PyResult<PyValidator> {
        let (me, reasoner) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at_reasoner(&reasoner)).py()?;
        Ok(PyValidator { inner })
    }

    /// ``(version_id, added, removed)`` from this version to ``other``.
    fn changes<'py>(
        &self,
        py: Python<'py>,
        other: PyRef<'_, PyValidator>,
    ) -> PyResult<Changes<'py>> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let c = py.compute(move || a.changes(&b)).py()?;
        changes_tuple(py, c)
    }

    /// The changes at each snapshot in order.
    fn timeline<'py>(
        &self,
        py: Python<'py>,
        versions: &Bound<'_, PyAny>,
    ) -> PyResult<Vec<Changes<'py>>> {
        let (me, versions) = (self.inner.clone(), snapshots(versions)?);
        let line = py.compute(move || me.timeline(&versions)).py()?;
        line.into_iter().map(|c| changes_tuple(py, c)).collect()
    }

    fn with_policy(&self, policy: &str) -> PyResult<PyValidator> {
        Ok(PyValidator {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }
}

/// Validates the graphs `graphs` of a snapshot, optionally limiting each SPARQL query step.
#[pyfunction]
#[pyo3(signature = (snapshot, shapes, policy, graphs, max_solutions=None))]
fn _shacl_validator(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    shapes: PyRef<'_, PyShapes>,
    policy: &str,
    graphs: GraphNames,
    #[pyo3(from_py_with = arg::max_solutions)] max_solutions: Option<u64>,
) -> PyResult<PyValidator> {
    let policy = parse_policy(policy)?;
    let graphs = graphs_arg(&graphs)?;
    let (s, shapes) = (snapshot.inner.clone(), shapes.inner.clone());
    let inner = py
        .compute(move || {
            Validator::build_on_with_limit(&s, &graphs, &shapes, policy, max_solutions)
        })
        .py()?;
    Ok(PyValidator { inner })
}

/// The versions in which each validation result appeared.
#[pyfunction]
#[pyo3(signature = (snapshot, shapes, policy, graphs, since, max_solutions=None))]
fn _shacl_history<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    shapes: PyRef<'_, PyShapes>,
    policy: &str,
    graphs: GraphNames,
    since: Option<&str>,
    #[pyo3(from_py_with = arg::max_solutions)] max_solutions: Option<u64>,
) -> PyResult<History<'py>> {
    let policy = parse_policy(policy)?;
    let graphs = graphs_arg(&graphs)?;
    let since = since.map(str::parse::<core::VersionId>).transpose().py()?;
    let (s, shapes) = (snapshot.inner.clone(), shapes.inner.clone());
    let found = py
        .compute(move || core::shacl::history(&s, &graphs, &shapes, policy, max_solutions, since))
        .py()?;
    history(py, found, |rows| list(py, rows.iter().map(result_tuple)))
}

/// [`_shacl_history`] of what a reasoner entails, through its version.
#[pyfunction]
#[pyo3(signature = (reasoner, shapes, policy, since, max_solutions=None))]
fn _shacl_history_of_reasoner<'py>(
    py: Python<'py>,
    reasoner: PyRef<'_, PyReasoner>,
    shapes: PyRef<'_, PyShapes>,
    policy: &str,
    since: Option<&str>,
    #[pyo3(from_py_with = arg::max_solutions)] max_solutions: Option<u64>,
) -> PyResult<History<'py>> {
    let policy = parse_policy(policy)?;
    let since = since.map(str::parse::<core::VersionId>).transpose().py()?;
    let (r, shapes) = (reasoner.inner.clone(), shapes.inner.clone());
    let found = py
        .compute(move || {
            core::shacl::history_of_reasoner(&r, &shapes, policy, max_solutions, since)
        })
        .py()?;
    history(py, found, |rows| list(py, rows.iter().map(result_tuple)))
}

/// Validates what a reasoner entails, optionally limiting each SPARQL query step.
#[pyfunction]
#[pyo3(signature = (reasoner, shapes, policy, max_solutions=None))]
fn _shacl_validator_of_reasoner(
    py: Python<'_>,
    reasoner: PyRef<'_, PyReasoner>,
    shapes: PyRef<'_, PyShapes>,
    policy: &str,
    #[pyo3(from_py_with = arg::max_solutions)] max_solutions: Option<u64>,
) -> PyResult<PyValidator> {
    let policy = parse_policy(policy)?;
    let (r, shapes) = (reasoner.inner.clone(), shapes.inner.clone());
    let inner = py
        .compute(move || Validator::from_reasoner_with_limit(&r, &shapes, policy, max_solutions))
        .py()?;
    Ok(PyValidator { inner })
}

/// Adds the SHACL classes and functions to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyShapesGraph>()?;
    m.add_class::<PyShapes>()?;
    m.add_class::<PyValidator>()?;
    m.add_function(wrap_pyfunction!(_shacl_shapes_graph, m)?)?;
    m.add_function(wrap_pyfunction!(_shacl_shapes, m)?)?;
    m.add_function(wrap_pyfunction!(_shacl_history, m)?)?;
    m.add_function(wrap_pyfunction!(_shacl_history_of_reasoner, m)?)?;
    m.add_function(wrap_pyfunction!(_shacl_validator, m)?)?;
    m.add_function(wrap_pyfunction!(_shacl_validator_of_reasoner, m)?)?;
    Ok(())
}

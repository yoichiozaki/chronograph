//! Bindings of SPARQL used by `chronograph.sparql`: queries over snapshots and updates of
//! workspaces. The documented API is the Python module; these functions are its native half.

mod standing;

use chronograph_core as core;
use core::rdf::Term;
use core::sparql::{self, QueryOptions, QueryResult, Solutions, UpdateOptions};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};

use crate::cancel::{Compute, Objects, items, list};
use crate::{PyGraph, PySnapshot, arg, query::error, to_py_err};

fn invalid(message: String) -> PyErr {
    to_py_err(core::Error::InvalidArgument(message))
}

/// The terms of `(name, node ID)` bindings.
fn bindings(items: Vec<(String, String)>) -> PyResult<Vec<(String, Term)>> {
    items
        .into_iter()
        .map(|(name, id)| {
            let term = Term::from_node_id(&id).map_err(|e| {
                invalid(format!(
                    "the value of parameter {name:?} is not a node ID: {e}"
                ))
            })?;
            Ok((name, term))
        })
        .collect()
}

fn triple_ids(t: &sparql::Assertion) -> (String, String, String) {
    (
        t.subject().to_node_id(),
        t.predicate().as_str().to_owned(),
        t.object().to_node_id(),
    )
}

fn solution_rows<'py>(py: Python<'py>, sol: &Solutions) -> PyResult<Bound<'py, PyList>> {
    node_rows(py, sol.rows())
}

/// Rows of terms as tuples of node IDs.
fn node_rows<'py>(py: Python<'py>, from: &[Vec<Option<Term>>]) -> PyResult<Bound<'py, PyList>> {
    let (rows, objects) = (PyList::empty(py), Objects::default());
    for row in from {
        objects.next(py)?;
        let ids: Vec<Option<String>> = row
            .iter()
            .map(|t| t.as_ref().map(Term::to_node_id))
            .collect();
        rows.append(PyTuple::new(py, ids)?)?;
    }
    Ok(rows)
}

/// Runs a query (see ``chronograph.sparql.query``) and returns ``("select", variables, rows)``
/// with rows of node IDs (``None`` for unbound), ``("ask", bool, None)`` or ``("graph", triples,
/// None)``.
#[pyfunction]
#[pyo3(signature = (snapshot, text, bindings=Vec::new(), base=None, now=None, seed=0, max_solutions=None))]
#[allow(clippy::too_many_arguments)]
fn _sparql_query<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    text: &str,
    bindings: Vec<(String, String)>,
    base: Option<String>,
    now: Option<String>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    #[pyo3(from_py_with = arg::max_solutions)] max_solutions: Option<u64>,
) -> PyResult<Bound<'py, PyTuple>> {
    let options = QueryOptions {
        base,
        bindings: self::bindings(bindings)?,
        now,
        seed,
        max_solutions,
    };
    let (s, owned) = (snapshot.inner.clone(), text.to_owned());
    let result = py
        .compute(move || sparql::query(&s, &owned, &options))?
        .map_err(|e| error(text, e))?;
    match result {
        QueryResult::Solutions(sol) => {
            let rows = solution_rows(py, &sol)?;
            let variables = PyTuple::new(py, sol.variables())?;
            PyTuple::new(
                py,
                [
                    "select".into_pyobject(py)?.into_any(),
                    variables.into_any(),
                    rows.into_any(),
                ],
            )
        }
        QueryResult::Boolean(b) => PyTuple::new(
            py,
            [
                "ask".into_pyobject(py)?.into_any(),
                pyo3::types::PyBool::new(py, b).to_owned().into_any(),
                py.None().into_bound(py),
            ],
        ),
        QueryResult::Graph(triples) => {
            let list = list(py, triples.iter().map(triple_ids))?;
            PyTuple::new(
                py,
                [
                    "graph".into_pyobject(py)?.into_any(),
                    list.into_any(),
                    py.None().into_bound(py),
                ],
            )
        }
    }
}

/// The plan of a query (see ``chronograph.sparql.explain``). ``run`` counts what its steps do.
#[pyfunction]
#[pyo3(signature = (snapshot, text, bindings=Vec::new(), run=false, base=None, now=None, seed=0, max_solutions=None))]
#[allow(clippy::too_many_arguments)]
fn _sparql_explain<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    text: &str,
    bindings: Vec<(String, String)>,
    run: bool,
    base: Option<String>,
    now: Option<String>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    #[pyo3(from_py_with = arg::max_solutions)] max_solutions: Option<u64>,
) -> PyResult<crate::query::Plan<'py>> {
    let options = QueryOptions {
        base,
        bindings: self::bindings(bindings)?,
        now,
        seed,
        max_solutions,
    };
    let (s, owned) = (snapshot.inner.clone(), text.to_owned());
    let plan = py
        .compute(move || sparql::explain(&s, &owned, &options, run))?
        .map_err(|e| error(text, e))?;
    crate::query::plan(py, &plan)
}

fn written(result: core::Result<QueryResult>, format: &str) -> core::Result<String> {
    let result = result?;
    match format {
        "json" => result.to_json(),
        "csv" => result.to_csv(),
        "tsv" => result.to_tsv(),
        "xml" => result.to_xml(),
        _ => Err(core::Error::InvalidArgument(format!(
            "{format:?} is no results format"
        ))),
    }
}

/// Writes solutions, whose rows are node IDs (``None`` for unbound), in the results format ``json``,
/// ``csv``, ``tsv`` or ``xml``.
#[pyfunction]
fn _sparql_solutions(
    py: Python<'_>,
    variables: Vec<String>,
    rows: &Bound<'_, PyAny>,
    format: &str,
) -> PyResult<String> {
    let rows = items(rows)?.map(|row| row?.extract::<Vec<Option<String>>>());
    let rows = rows.collect::<PyResult<Vec<_>>>()?;
    py.compute(|| {
        let term = |id: Option<String>| id.map(|id| Term::from_node_id(&id)).transpose();
        let terms = |row: Vec<Option<String>>| {
            core::cancel::poll();
            row.into_iter().map(term).collect()
        };
        let rows: core::Result<_> = rows.into_iter().map(terms).collect();
        let solutions = rows.and_then(|rows| Solutions::new(variables, rows));
        written(solutions.map(QueryResult::Solutions), format)
    })?
    .map_err(to_py_err)
}

/// Writes the answer of an ``ASK`` query in the results format ``json`` or ``xml``.
#[pyfunction]
fn _sparql_boolean(value: bool, format: &str) -> PyResult<String> {
    written(Ok(QueryResult::Boolean(value)), format).map_err(to_py_err)
}

/// Runs an update request with node ID bindings on ``graph`` (see ``chronograph.sparql.update``) and
/// returns ``(operations, deleted, inserted)``. On error the workspace is unchanged.
#[pyfunction]
#[pyo3(signature = (graph, text, bindings=Vec::new(), base=None, now=None, seed=0, max_solutions=None))]
#[allow(clippy::too_many_arguments)]
fn _sparql_update(
    py: Python<'_>,
    graph: PyRef<'_, PyGraph>,
    text: &str,
    bindings: Vec<(String, String)>,
    base: Option<String>,
    now: Option<String>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    #[pyo3(from_py_with = arg::max_solutions)] max_solutions: Option<u64>,
) -> PyResult<(usize, usize, usize)> {
    let options = UpdateOptions {
        base,
        bindings: self::bindings(bindings)?,
        now,
        seed,
        max_solutions,
    };
    let owned = text.to_owned();
    let stats = graph
        .taken(py, |g| {
            py.compute(move || sparql::update(g, &owned, &options))
        })?
        .map_err(|e| error(text, e))?;
    Ok((stats.operations, stats.deleted, stats.inserted))
}

/// Adds the SPARQL functions to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    standing::register(m)?;
    m.add_function(wrap_pyfunction!(_sparql_query, m)?)?;
    m.add_function(wrap_pyfunction!(_sparql_explain, m)?)?;
    m.add_function(wrap_pyfunction!(_sparql_update, m)?)?;
    m.add_function(wrap_pyfunction!(_sparql_solutions, m)?)?;
    m.add_function(wrap_pyfunction!(_sparql_boolean, m)?)?;
    Ok(())
}

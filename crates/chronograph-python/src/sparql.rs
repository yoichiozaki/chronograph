//! Bindings of SPARQL used by `chronograph.sparql`: queries over snapshots and updates of
//! workspaces. The documented API is the Python module; these functions are its native half.

use chronograph_core as core;
use core::rdf::{Term, Triple};
use core::sparql::{self, QueryOptions, QueryResult, UpdateOptions};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};

use crate::cancel::Compute;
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

fn triple_ids(t: &Triple) -> (String, String, String) {
    (
        t.subject().to_node_id(),
        t.predicate().as_str().to_owned(),
        t.object().to_node_id(),
    )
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
            let rows = PyList::empty(py);
            for row in sol.rows() {
                let ids: Vec<Option<String>> = row
                    .iter()
                    .map(|t| t.as_ref().map(Term::to_node_id))
                    .collect();
                rows.append(PyTuple::new(py, ids)?)?;
            }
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
            let list = PyList::empty(py);
            for t in &triples {
                list.append(triple_ids(t))?;
            }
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

/// Runs an update request on the workspace ``graph`` (see ``chronograph.sparql.update``) and
/// returns ``(operations, deleted, inserted)``. On error the workspace is unchanged.
#[pyfunction]
#[pyo3(signature = (graph, text, base=None, now=None, seed=0, max_solutions=None))]
fn _sparql_update(
    py: Python<'_>,
    graph: PyRef<'_, PyGraph>,
    text: &str,
    base: Option<String>,
    now: Option<String>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    #[pyo3(from_py_with = arg::max_solutions)] max_solutions: Option<u64>,
) -> PyResult<(usize, usize, usize)> {
    let options = UpdateOptions {
        base,
        now,
        seed,
        max_solutions,
    };
    let owned = text.to_owned();
    let stats = {
        let mut guard = graph.lock(py)?;
        let g: &mut core::Graph = &mut guard;
        py.detach(move || sparql::update(g, &owned, &options))
    }
    .map_err(|e| error(text, e))?;
    Ok((stats.operations, stats.deleted, stats.inserted))
}

/// Adds the SPARQL functions to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(_sparql_query, m)?)?;
    m.add_function(wrap_pyfunction!(_sparql_update, m)?)?;
    Ok(())
}

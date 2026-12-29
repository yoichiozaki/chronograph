//! Functions of the library in the form in which the backend needs them.

use chronograph_core as core;
use core::algorithms::ordered;
use pyo3::prelude::*;

use crate::cancel::Compute;
use crate::{IntoPyResult, PySnapshot};

/// The communities of ``greedy_modularity_communities`` as the places of their nodes, each at the place of the node
/// that the others have joined. The other places are empty. There are more than ``best_n`` if no two are adjacent.
#[pyfunction]
#[pyo3(signature = (snapshot, resolution, cutoff, best_n = None, *, weighted = false))]
fn _greedy_modularity_communities(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    resolution: f64,
    cutoff: usize,
    best_n: Option<usize>,
    weighted: bool,
) -> PyResult<Vec<Vec<usize>>> {
    let version = &snapshot.inner;
    py.compute(|| ordered::merged_by_modularity(version, resolution, cutoff, best_n, weighted))
        .py()
}

/// The similarities of ``simrank_similarity`` as rows, once the values change by at most ``absolute`` and the share
/// ``relative`` of the new ones; None if that takes more iterations.
#[pyfunction]
#[pyo3(signature = (snapshot, importance_factor, max_iterations, *, absolute, relative, weighted = false))]
fn _simrank_similarity(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    importance_factor: f64,
    max_iterations: u32,
    absolute: f64,
    relative: f64,
    weighted: bool,
) -> PyResult<Option<Vec<Vec<f64>>>> {
    let version = &snapshot.inner;
    let n = version.node_count();
    let found = py
        .compute(|| {
            let close = |old: f64, new: f64| {
                old == new || (old - new).abs() <= absolute + relative * new.abs()
            };
            ordered::simrank(version, importance_factor, max_iterations, weighted, close)
        })
        .py()?;
    Ok(found.map(|sim| sim.chunks(n.max(1)).map(<[f64]>::to_vec).collect()))
}

/// The values of ``square_clustering`` by place, None where no square is possible.
#[pyfunction]
fn _square_clustering(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
) -> PyResult<Vec<Option<f64>>> {
    let version = &snapshot.inner;
    py.compute(|| ordered::square_shares(version)).py()
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(_greedy_modularity_communities, m)?)?;
    m.add_function(wrap_pyfunction!(_simrank_similarity, m)?)?;
    m.add_function(wrap_pyfunction!(_square_clustering, m)?)?;
    Ok(())
}

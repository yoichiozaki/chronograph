//! Bindings of the real-valued cost functions: fractional and negative weights read from an
//! edge attribute (``weight``, default ``"weight"``; edges without it cost their int weight).
//! Ints stay exact, also beyond ``2**53``.

use chronograph_core::algorithms as alg;
use pyo3::prelude::*;

use super::{Out, ToPy, ids, refs};
use crate::cancel::Compute;
use crate::{IntoPyResult, PySnapshot, arg, check_id};

macro_rules! pair_binding {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, source, target, *, weight = "weight"))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            source: &Bound<'_, PyAny>,
            target: &Bound<'_, PyAny>,
            weight: &str,
        ) -> Out<'py> {
            let (g, s, t, w) = (
                snapshot.inner.clone(),
                check_id(source, "source")?,
                check_id(target, "target")?,
                weight.to_owned(),
            );
            py.compute(move || alg::$name(&g, &s, &t, &w)).py()?.to_py(py)
        }
    };
}

pair_binding!(
    /// A cheapest path ``source → target`` as a node list (Dijkstra), or None if ``target`` is
    /// unreachable. Costs come from the edge attribute ``weight`` and must be nonnegative
    /// (InvalidValueError otherwise; use ``bellman_ford_path``).
    dijkstra_path
);
pair_binding!(
    /// Cost of a cheapest path ``source → target`` as a float (Dijkstra), or None.
    dijkstra_path_length
);
pair_binding!(
    /// A cheapest path ``source → target`` under costs that may be negative (Bellman–Ford), or
    /// None; NegativeCycleError if a negative cycle is reachable from ``source``.
    bellman_ford_path
);
pair_binding!(
    /// Cost of a cheapest path ``source → target`` under costs that may be negative
    /// (Bellman–Ford), or None; NegativeCycleError if a negative cycle is reachable.
    bellman_ford_path_length
);

macro_rules! source_cutoff_binding {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, source, *, weight = "weight", cutoff = None))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            source: &Bound<'_, PyAny>,
            weight: &str,
            #[pyo3(from_py_with = arg::cutoff)] cutoff: Option<alg::Cutoff>,
        ) -> Out<'py> {
            let (g, s, w) = (snapshot.inner.clone(), check_id(source, "source")?, weight.to_owned());
            py.compute(move || alg::$name(&g, &s, &w, cutoff.unwrap_or_default())).py()?.to_py(py)
        }
    };
}

source_cutoff_binding!(
    /// ``({node: cost}, {node: path})`` for every node reached from ``source`` with cost at most
    /// ``cutoff`` (Dijkstra; nonnegative costs), and for ``source`` with any ``cutoff``.
    single_source_dijkstra
);
source_cutoff_binding!(
    /// ``{node: cost}`` for every node reached from ``source`` with cost at most ``cutoff``
    /// (Dijkstra; nonnegative costs), and for ``source`` with any ``cutoff``.
    single_source_dijkstra_path_length
);

macro_rules! source_binding {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, source, *, weight = "weight"))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            source: &Bound<'_, PyAny>,
            weight: &str,
        ) -> Out<'py> {
            let (g, s, w) = (snapshot.inner.clone(), check_id(source, "source")?, weight.to_owned());
            py.compute(move || alg::$name(&g, &s, &w)).py()?.to_py(py)
        }
    };
}

source_binding!(
    /// ``({node: cost}, {node: path})`` for every node reached from ``source`` under costs that
    /// may be negative (Bellman–Ford); NegativeCycleError if a negative cycle is reachable.
    single_source_bellman_ford
);
source_binding!(
    /// ``{node: cost}`` for every node reached from ``source`` (Bellman–Ford).
    single_source_bellman_ford_path_length
);
source_binding!(
    /// A cycle of negative total cost reachable from ``source``, as ``[x, ..., x]`` starting at
    /// its smallest node ID, or None if there is none.
    find_negative_cycle
);

macro_rules! graph_binding {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, *, weight = "weight"))]
        fn $name<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>, weight: &str) -> Out<'py> {
            let (g, w) = (snapshot.inner.clone(), weight.to_owned());
            py.compute(move || alg::$name(&g, &w)).py()?.to_py(py)
        }
    };
}

macro_rules! rows_binding {
    ($(#[$doc:meta])* $name:ident, $rows:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, *, weight = "weight", sources = None))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            weight: &str,
            sources: Option<&Bound<'_, PyAny>>,
        ) -> Out<'py> {
            let (g, w) = (snapshot.inner.clone(), weight.to_owned());
            let sources = sources.map(|s| ids(s, "sources")).transpose()?;
            py.compute(move || match sources {
                Some(s) => alg::$rows(&g, &w)?.collect_sources(&refs(&s)),
                None => alg::$name(&g, &w),
            }).py()?.to_py(py)
        }
    };
}

rows_binding!(
    /// ``{source: {target: cost}}`` for all pairs under costs that may be negative (Bellman–Ford
    /// from every node). Supply ``sources`` to compute only those rows, once per distinct source
    /// in ID order. NegativeCycleError if a negative cycle is reachable from any selected source.
    all_pairs_bellman_ford_path_length,
    all_pairs_bellman_ford_path_length_rows
);
graph_binding!(
    /// Whether the graph has a cycle of negative total cost anywhere (a negative undirected
    /// edge counts, as in NetworkX). Costs are added exactly, ints and floats.
    negative_edge_cycle
);
rows_binding!(
    /// ``{source: {target: path}}`` cheapest paths for all pairs under costs that may be
    /// negative (Johnson's reweighting); NegativeCycleError if the graph has a negative cycle.
    /// Supply ``sources`` to compute only those rows, once per distinct source in ID order.
    johnson,
    johnson_rows
);
graph_binding!(
    /// Minimum spanning forest of an undirected graph under the costs in ``weight`` (Kruskal,
    /// ties by ID), as ``(u, v, cost)`` with ``u <= v``, sorted.
    minimum_spanning_edges
);
graph_binding!(
    /// Maximum spanning forest of an undirected graph under the costs in ``weight``, as for
    /// ``minimum_spanning_edges``.
    maximum_spanning_edges
);

/// ``{source: {target: cost}}`` for all pairs up to ``cutoff`` (Dijkstra from every node;
/// nonnegative costs), and for every node with itself with any ``cutoff``.
/// Supply ``sources`` to compute only those rows, once per distinct source in ID order.
#[pyfunction]
#[pyo3(signature = (snapshot, *, weight = "weight", cutoff = None, sources = None))]
fn all_pairs_dijkstra_path_length<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weight: &str,
    #[pyo3(from_py_with = arg::cutoff)] cutoff: Option<alg::Cutoff>,
    sources: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let (g, w) = (snapshot.inner.clone(), weight.to_owned());
    let sources = sources.map(|s| ids(s, "sources")).transpose()?;
    let cutoff = cutoff.unwrap_or_default();
    py.compute(move || match sources {
        Some(s) => {
            alg::all_pairs_dijkstra_path_length_rows(&g, &w, cutoff)?.collect_sources(&refs(&s))
        }
        None => alg::all_pairs_dijkstra_path_length(&g, &w, cutoff),
    })
    .py()?
    .to_py(py)
}

/// ``{node: cost}`` from the nearest of ``sources``, up to ``cutoff`` (Dijkstra; nonnegative
/// costs), and for ``sources`` with any ``cutoff``.
#[pyfunction]
#[pyo3(signature = (snapshot, sources, *, weight = "weight", cutoff = None))]
fn multi_source_dijkstra_path_length<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    sources: &Bound<'_, PyAny>,
    weight: &str,
    #[pyo3(from_py_with = arg::cutoff)] cutoff: Option<alg::Cutoff>,
) -> Out<'py> {
    let (g, s, w) = (
        snapshot.inner.clone(),
        ids(sources, "sources")?,
        weight.to_owned(),
    );
    py.compute(move || {
        alg::multi_source_dijkstra_path_length(&g, &refs(&s), &w, cutoff.unwrap_or_default())
    })
    .py()?
    .to_py(py)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($f:ident),* $(,)?) => {$(m.add_function(wrap_pyfunction!($f, m)?)?;)*};
    }
    add!(
        dijkstra_path,
        dijkstra_path_length,
        single_source_dijkstra,
        single_source_dijkstra_path_length,
        multi_source_dijkstra_path_length,
        all_pairs_dijkstra_path_length,
        bellman_ford_path,
        bellman_ford_path_length,
        single_source_bellman_ford,
        single_source_bellman_ford_path_length,
        all_pairs_bellman_ford_path_length,
        negative_edge_cycle,
        find_negative_cycle,
        johnson,
        minimum_spanning_edges,
        maximum_spanning_edges,
    );
    Ok(())
}

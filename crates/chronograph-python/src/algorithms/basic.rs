//! Bindings of traversal, shortest paths, distance measures, components and centrality.

use std::cell::RefCell;

use chronograph_core as core;
use core::algorithms as alg;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyString};

use super::{Out, ToPy, ids, one_or_many, opt_id, refs};
use crate::cancel::{Compute, program};
use crate::{IntoPyResult, PySnapshot, arg, check_id, exc, type_name};

// ---------------------------------------------------------------------------------------------
// Traversal

/// Breadth-first tree edges ``(parent, child)`` from ``source`` in visit order; ``reverse``
/// searches a directed graph against edge direction. A ``depth_limit`` of d expands no node at
/// depth d.
#[pyfunction]
#[pyo3(signature = (snapshot, source, *, reverse = false, depth_limit = None))]
fn bfs_edges<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    reverse: bool,
    #[pyo3(from_py_with = arg::depth_limit)] depth_limit: Option<usize>,
) -> Out<'py> {
    let (g, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    py.compute(move || alg::bfs_edges(&g, &s, reverse, depth_limit))
        .py()?
        .to_py(py)
}

/// Breadth-first layers from one source or an iterable of sources: layer k holds the nodes at
/// k hops from the nearest source, each layer sorted.
#[pyfunction]
fn bfs_layers<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    sources: &Bound<'_, PyAny>,
) -> Out<'py> {
    let (g, s) = (snapshot.inner.clone(), one_or_many(sources, "sources")?);
    py.compute(move || alg::bfs_layers(&g, &refs(&s)))
        .py()?
        .to_py(py)
}

/// ``{node: parent}`` for every node of the breadth-first tree from ``source``.
#[pyfunction]
#[pyo3(signature = (snapshot, source, *, depth_limit = None))]
fn bfs_predecessors<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = arg::depth_limit)] depth_limit: Option<usize>,
) -> Out<'py> {
    let (g, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    py.compute(move || alg::bfs_predecessors(&g, &s, depth_limit))
        .py()?
        .to_py(py)
}

/// ``{node: [children]}`` of the breadth-first tree from ``source`` (other leaves omitted; the
/// source is always present).
#[pyfunction]
#[pyo3(signature = (snapshot, source, *, depth_limit = None))]
fn bfs_successors<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = arg::depth_limit)] depth_limit: Option<usize>,
) -> Out<'py> {
    let (g, s) = (snapshot.inner.clone(), check_id(source, "source")?);
    py.compute(move || alg::bfs_successors(&g, &s, depth_limit))
        .py()?
        .to_py(py)
}

macro_rules! dfs_binding {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, source = None, *, depth_limit = None))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            source: Option<&Bound<'_, PyAny>>,
            #[pyo3(from_py_with = arg::depth_limit)] depth_limit: Option<usize>,
        ) -> Out<'py> {
            let (g, s) = (snapshot.inner.clone(), opt_id(source, "source")?);
            py.compute(move || alg::$name(&g, s.as_deref(), depth_limit))
                .py()?
                .to_py(py)
        }
    };
}

dfs_binding!(
    /// Depth-first tree edges in discovery order, from ``source`` or from every unvisited node
    /// in ID order. As in NetworkX, a start node is expanded whatever ``depth_limit`` is, so 0 gives
    /// what 1 gives.
    dfs_edges
);
dfs_binding!(
    /// Depth-first preorder (see ``dfs_edges``).
    dfs_preorder_nodes
);
dfs_binding!(
    /// Depth-first postorder (see ``dfs_edges``); nodes at the depth limit, other than
    /// a start node, are not expanded and do not appear.
    dfs_postorder_nodes
);
dfs_binding!(
    /// ``{node: parent}`` of the depth-first forest.
    dfs_predecessors
);
dfs_binding!(
    /// ``{node: [children]}`` of the depth-first forest (leaves omitted).
    dfs_successors
);

macro_rules! node_binding {
    ($(#[$doc:meta])* $name:ident, $arg:literal) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            node: &Bound<'_, PyAny>,
        ) -> Out<'py> {
            let (g, v) = (snapshot.inner.clone(), check_id(node, $arg)?);
            py.compute(move || alg::$name(&g, &v)).py()?.to_py(py)
        }
    };
}

node_binding!(
    /// Nodes reachable from ``node``, excluding it, sorted.
    descendants,
    "node"
);
node_binding!(
    /// Nodes that reach ``node``, excluding it, sorted.
    ancestors,
    "node"
);
node_binding!(
    /// The connected component containing ``node``, sorted (undirected graphs).
    node_connected_component,
    "node"
);
node_binding!(
    /// Whether ``node`` has no incident edges.
    is_isolate,
    "node"
);

/// Whether ``target`` is reachable from ``source``.
#[pyfunction]
fn has_path(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let g = snapshot.inner.clone();
    let (s, t) = (check_id(source, "source")?, check_id(target, "target")?);
    py.compute(move || alg::has_path(&g, &s, &t)).py()
}

// ---------------------------------------------------------------------------------------------
// Shortest paths

macro_rules! pair_binding {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, source, target, *, weighted = true))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            source: &Bound<'_, PyAny>,
            target: &Bound<'_, PyAny>,
            weighted: bool,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let (s, t) = (check_id(source, "source")?, check_id(target, "target")?);
            py.compute(move || alg::$name(&g, &s, &t, weighted))
                .py()?
                .to_py(py)
        }
    };
}

pair_binding!(
    /// Length of a shortest path (hops when ``weighted=False``), None if unreachable.
    shortest_path_length
);
pair_binding!(
    /// ``(length, path)`` of a shortest path by bidirectional search, None if unreachable.
    bidirectional_dijkstra
);

/// Shortest simple paths from ``source`` to ``target`` in lexicographic ID order,
/// stopping after ``limit`` paths (default: all).
#[pyfunction]
#[pyo3(signature = (snapshot, source, target, *, weighted = true, limit = None))]
fn all_shortest_paths<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
    weighted: bool,
    #[pyo3(from_py_with = arg::limit)] limit: Option<usize>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (s, t) = (check_id(source, "source")?, check_id(target, "target")?);
    py.compute(move || alg::all_shortest_paths_with_limit(&g, &s, &t, weighted, limit))
        .py()?
        .to_py(py)
}

macro_rules! from_one_binding {
    ($(#[$doc:meta])* $name:ident, $arg:literal) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, node, *, weighted = true, cutoff = None))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            node: &Bound<'_, PyAny>,
            weighted: bool,
            #[pyo3(from_py_with = arg::cutoff)] cutoff: Option<u128>,
        ) -> Out<'py> {
            let (g, v) = (snapshot.inner.clone(), check_id(node, $arg)?);
            py.compute(move || alg::$name(&g, &v, weighted, cutoff))
                .py()?
                .to_py(py)
        }
    };
}

from_one_binding!(
    /// ``{node: distance}`` from ``node`` (the source) to every node it reaches, up to
    /// ``cutoff``.
    single_source_shortest_path_length,
    "source"
);
from_one_binding!(
    /// ``{node: distance}`` to ``node`` (the target) from every node that reaches it.
    single_target_shortest_path_length,
    "target"
);
from_one_binding!(
    /// ``{node: path}``: one shortest path from ``node`` (the source) to every node it
    /// reaches.
    single_source_shortest_path,
    "source"
);

/// ``{node: distance}`` from the nearest of ``sources``, up to ``cutoff``.
#[pyfunction]
#[pyo3(signature = (snapshot, sources, *, weighted = true, cutoff = None))]
fn multi_source_shortest_path_length<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    sources: &Bound<'_, PyAny>,
    weighted: bool,
    #[pyo3(from_py_with = arg::cutoff)] cutoff: Option<u128>,
) -> Out<'py> {
    let (g, s) = (snapshot.inner.clone(), ids(sources, "sources")?);
    py.compute(move || alg::multi_source_shortest_path_length(&g, &refs(&s), weighted, cutoff))
        .py()?
        .to_py(py)
}

/// Graph Voronoi cells: ``({center: [nodes nearest to it]}, [unreachable nodes])``.
#[pyfunction]
#[pyo3(signature = (snapshot, centers, *, weighted = true))]
fn voronoi_cells<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    centers: &Bound<'_, PyAny>,
    weighted: bool,
) -> Out<'py> {
    let (g, c) = (snapshot.inner.clone(), ids(centers, "centers")?);
    py.compute(move || alg::voronoi_cells(&g, &refs(&c), weighted))
        .py()?
        .to_py(py)
}

/// Validated value returned by an A* heuristic: an int in ``0..2**128``.
fn heuristic_value(x: &Bound<'_, PyAny>) -> PyResult<u128> {
    if x.is_instance_of::<PyBool>() || !arg::is_index(x)? {
        return Err(PyTypeError::new_err(format!(
            "heuristic must return an int, not {}",
            type_name(x)
        )));
    }
    let int = arg::index(x)?;
    if let Ok(value) = int.extract::<u128>() {
        return Ok(value);
    }
    if !int.lt(0)? {
        return Err(exc::LimitExceededError::new_err((
            "heuristic value exceeds 2**128 - 1",
        )));
    }
    // The value itself only while it is small: formatting a huge int can fail (Python limits
    // int-to-str conversions) and would not help.
    let got = int
        .extract::<i128>()
        .map_or_else(|_| "an int below -2**127".to_owned(), |v| v.to_string());
    Err(exc::InvalidValueError::new_err((format!(
        "heuristic must return a nonnegative int, got {got}"
    ),)))
}

fn astar(
    py: Python<'_>,
    snapshot: &PySnapshot,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
    heuristic: Option<&Bound<'_, PyAny>>,
    weighted: bool,
) -> PyResult<Option<(u128, alg::Path)>> {
    let g = snapshot.inner.clone();
    let (s, t) = (check_id(source, "source")?, check_id(target, "target")?);
    let Some(h) = heuristic.filter(|h| !h.is_none()) else {
        return py
            .compute(move || alg::astar_path(&g, &s, &t, weighted, &mut |_| Ok(0)))
            .py();
    };
    if !h.is_callable() {
        return Err(PyTypeError::new_err(format!(
            "heuristic must be callable, not {}",
            type_name(h)
        )));
    }
    let goal = PyString::new(py, &t);
    // The search keeps the interpreter: to take it for every estimate can last a thousand times as
    // long while other threads run. What comes before it, the adjacency of the snapshot, is made
    // without it, here by the shortest of all searches.
    py.compute(|| alg::has_path(&g, &s, &s))?.py()?;
    let failure: RefCell<Option<PyErr>> = RefCell::new(None);
    let mut estimate = |node: &str| -> core::Result<u128> {
        program(|_| heuristic_value(&h.call1((node, &goal))?)).map_err(|e| {
            *failure.borrow_mut() = Some(e.into());
            core::Error::InvalidArgument("the heuristic failed".into())
        })
    };
    let found = py.compute_attached(|| alg::astar_path(&g, &s, &t, weighted, &mut estimate))?;
    if let Some(e) = failure.into_inner() {
        return Err(e);
    }
    found.py()
}

/// One shortest path found by A* search, None if unreachable. ``heuristic(node, target)``
/// must return a nonnegative int estimate of the remaining cost; with an admissible estimate
/// (never above the true cost) the path is optimal. Without one A* is Dijkstra's algorithm.
/// An estimate that is not consistent (it falls by more than an edge's weight along the edge)
/// can make the search expand nodes again, in the worst case exponentially often; the heuristic
/// is called once per node all the same.
#[pyfunction]
#[pyo3(signature = (snapshot, source, target, heuristic = None, *, weighted = true))]
fn astar_path<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
    heuristic: Option<&Bound<'_, PyAny>>,
    weighted: bool,
) -> Out<'py> {
    astar(py, &snapshot, source, target, heuristic, weighted)?
        .map(|(_, path)| path)
        .to_py(py)
}

/// Length of the path ``astar_path`` finds, None if unreachable.
#[pyfunction]
#[pyo3(signature = (snapshot, source, target, heuristic = None, *, weighted = true))]
fn astar_path_length<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
    heuristic: Option<&Bound<'_, PyAny>>,
    weighted: bool,
) -> Out<'py> {
    astar(py, &snapshot, source, target, heuristic, weighted)?
        .map(|(length, _)| length)
        .to_py(py)
}

/// ``{source: {target: distance}}`` for every connected ordered pair, up to ``cutoff``.
/// Supply ``sources`` to compute only those rows, once per distinct source in ID order.
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = true, cutoff = None, sources = None))]
fn all_pairs_shortest_path_length<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
    #[pyo3(from_py_with = arg::cutoff)] cutoff: Option<u128>,
    sources: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let sources = sources.map(|s| ids(s, "sources")).transpose()?;
    py.compute(move || match sources {
        Some(s) => alg::all_pairs_shortest_path_length_rows(&g, weighted, cutoff)
            .collect_sources(&refs(&s)),
        None => alg::all_pairs_shortest_path_length(&g, weighted, cutoff),
    })
    .py()?
    .to_py(py)
}

/// ``{source: {target: path}}`` for every connected ordered pair, up to ``cutoff``.
/// Supply ``sources`` to compute only those rows, once per distinct source in ID order.
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = true, cutoff = None, sources = None))]
fn all_pairs_shortest_path<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
    #[pyo3(from_py_with = arg::cutoff)] cutoff: Option<u128>,
    sources: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let sources = sources.map(|s| ids(s, "sources")).transpose()?;
    py.compute(move || match sources {
        Some(s) => {
            alg::all_pairs_shortest_path_rows(&g, weighted, cutoff).collect_sources(&refs(&s))
        }
        None => alg::all_pairs_shortest_path(&g, weighted, cutoff),
    })
    .py()?
    .to_py(py)
}

/// All-pairs distances by the Floyd–Warshall recurrence (O(n^3); for small dense graphs).
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = true))]
fn floyd_warshall<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::floyd_warshall(&g, weighted))
        .py()?
        .to_py(py)
}

/// The k shortest simple paths as ``(length, path)`` in non-decreasing length (Yen); fewer if
/// no more exist.
#[pyfunction]
#[pyo3(signature = (snapshot, source, target, k, *, weighted = true))]
fn k_shortest_paths<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = arg::k)] k: usize,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (s, t) = (check_id(source, "source")?, check_id(target, "target")?);
    py.compute(move || alg::k_shortest_paths(&g, &s, &t, k, weighted))
        .py()?
        .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Distance measures

/// ``{node: eccentricity}``, or the eccentricity of ``v`` if given (one search from ``v``).
/// NotConnectedError if some node cannot reach another, or, for ``v``, if ``v`` cannot reach
/// every node.
#[pyfunction]
#[pyo3(signature = (snapshot, v = None, *, weighted = true))]
fn eccentricity<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    v: Option<&Bound<'_, PyAny>>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    match opt_id(v, "v")? {
        None => py
            .compute(move || alg::eccentricity(&g, weighted))
            .py()?
            .to_py(py),
        Some(id) => py
            .compute(move || alg::node_eccentricity(&g, &id, weighted))
            .py()?
            .to_py(py),
    }
}

macro_rules! weighted_binding {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, *, weighted = true))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            weighted: bool,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g, weighted)).py()?.to_py(py)
        }
    };
}

weighted_binding!(
    /// Largest eccentricity (NotConnectedError if disconnected).
    diameter
);
weighted_binding!(
    /// Smallest eccentricity (NotConnectedError if disconnected).
    radius
);
weighted_binding!(
    /// Nodes of minimum eccentricity, sorted.
    center
);
weighted_binding!(
    /// Nodes of maximum eccentricity, sorted.
    periphery
);
weighted_binding!(
    /// Nodes minimizing the sum of distances to all others, sorted.
    barycenter
);
weighted_binding!(
    /// Mean distance over ordered pairs of distinct nodes (0.0 for one node).
    average_shortest_path_length
);
weighted_binding!(
    /// Sum of distances over all pairs (unordered if undirected), None if disconnected; exact, and
    /// LimitExceededError only if it does not fit 128 bits itself.
    wiener_index
);

/// ``1 / d(u, v)`` in hops, 0.0 if unreachable (undirected graphs).
#[pyfunction]
fn efficiency(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    u: &Bound<'_, PyAny>,
    v: &Bound<'_, PyAny>,
) -> PyResult<f64> {
    let g = snapshot.inner.clone();
    let (a, b) = (check_id(u, "u")?, check_id(v, "v")?);
    py.compute(move || alg::efficiency(&g, &a, &b)).py()
}

macro_rules! plain_binding {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g)).py()?.to_py(py)
        }
    };
}

macro_rules! infallible_binding {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g))?.to_py(py)
        }
    };
}

plain_binding!(
    /// Average efficiency over ordered pairs of distinct nodes (undirected graphs).
    global_efficiency
);
plain_binding!(
    /// Mean global efficiency of each node's neighborhood (undirected graphs).
    local_efficiency
);

// ---------------------------------------------------------------------------------------------
// Components

plain_binding!(
    /// Connected components of an undirected graph, each sorted, sorted by smallest member.
    connected_components
);
plain_binding!(
    /// Number of connected components of an undirected graph.
    number_connected_components
);
plain_binding!(
    /// Whether an undirected graph is connected.
    is_connected
);
plain_binding!(
    /// Weakly connected components of a directed graph.
    weakly_connected_components
);
plain_binding!(
    /// Number of weakly connected components of a directed graph.
    number_weakly_connected_components
);
plain_binding!(
    /// Whether a directed graph is weakly connected.
    is_weakly_connected
);
infallible_binding!(
    /// Number of strongly connected components (connected components if undirected).
    number_strongly_connected_components
);
plain_binding!(
    /// Whether every node reaches every other node.
    is_strongly_connected
);
plain_binding!(
    /// ``(components, edges)``: strongly connected components ordered by smallest member and
    /// the edges between them as index pairs.
    condensation
);
plain_binding!(
    /// Strongly connected components that no edge leaves (directed graphs).
    attracting_components
);
plain_binding!(
    /// Number of attracting components (directed graphs).
    number_attracting_components
);
plain_binding!(
    /// Whether a directed graph is a single attracting component.
    is_attracting_component
);
plain_binding!(
    /// Whether one of every two nodes reaches the other (directed graphs).
    is_semiconnected
);
plain_binding!(
    /// Biconnected components as sorted node lists (undirected graphs).
    biconnected_components
);
plain_binding!(
    /// Biconnected components as sorted edge lists (undirected graphs).
    biconnected_component_edges
);
plain_binding!(
    /// Whether an undirected graph is biconnected.
    is_biconnected
);
infallible_binding!(
    /// Nodes without incident edges, sorted.
    isolates
);
infallible_binding!(
    /// Number of nodes without incident edges.
    number_of_isolates
);

// ---------------------------------------------------------------------------------------------
// Centrality

infallible_binding!(
    /// ``{node: degree / (n - 1)}``.
    degree_centrality
);
plain_binding!(
    /// ``{node: in-degree / (n - 1)}`` (directed graphs).
    in_degree_centrality
);
plain_binding!(
    /// ``{node: out-degree / (n - 1)}`` (directed graphs).
    out_degree_centrality
);

/// Closeness centrality from incoming distances, Wasserman–Faust scaled when
/// ``wf_improved``.
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = true, wf_improved = true))]
fn closeness_centrality<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
    wf_improved: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::closeness_centrality(&g, weighted, wf_improved))?
        .to_py(py)
}

/// Harmonic centrality: sum of reciprocal incoming distances.
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = true))]
fn harmonic_centrality<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::harmonic_centrality(&g, weighted))?
        .to_py(py)
}

/// Betweenness centrality (Brandes). With ``k``, estimated from k sources sampled with
/// ``seed``.
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = true, normalized = true, endpoints = false, k = None, seed = 0))]
fn betweenness_centrality<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
    normalized: bool,
    endpoints: bool,
    #[pyo3(from_py_with = arg::k)] k: Option<usize>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    match k {
        None => py
            .compute(move || alg::betweenness_centrality(&g, weighted, normalized, endpoints))?
            .to_py(py),
        Some(k) => py
            .compute(move || {
                alg::approximate_betweenness_centrality(
                    &g, k, seed, weighted, normalized, endpoints,
                )
            })
            .py()?
            .to_py(py),
    }
}

/// Betweenness counted over paths from ``sources`` to ``targets`` only.
#[pyfunction]
#[pyo3(signature = (snapshot, sources, targets, *, weighted = true, normalized = false))]
fn betweenness_centrality_subset<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    sources: &Bound<'_, PyAny>,
    targets: &Bound<'_, PyAny>,
    weighted: bool,
    normalized: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (s, t) = (ids(sources, "sources")?, ids(targets, "targets")?);
    py.compute(move || {
        alg::betweenness_centrality_subset(&g, &refs(&s), &refs(&t), weighted, normalized)
    })
    .py()?
    .to_py(py)
}

/// ``{(u, v): betweenness}`` of every edge.
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = true, normalized = true))]
fn edge_betweenness_centrality<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
    normalized: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::edge_betweenness_centrality(&g, weighted, normalized))?
        .to_py(py)
}

/// Eigenvector centrality by power iteration (ConvergenceError after ``max_iter``).
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = false, max_iter = 100, tol = 1e-6))]
fn eigenvector_centrality<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
    #[pyo3(from_py_with = arg::max_iter)] max_iter: u32,
    #[pyo3(from_py_with = arg::tol)] tol: f64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::eigenvector_centrality(&g, weighted, max_iter, tol))
        .py()?
        .to_py(py)
}

/// Katz centrality ``x = alpha * A^T x + beta`` by power iteration. ``normalized`` scores do not
/// depend on the size of ``beta``.
#[pyfunction]
#[pyo3(signature = (snapshot, *, alpha = 0.1, beta = 1.0, weighted = false, max_iter = 1000, tol = 1e-6, normalized = true))]
#[allow(clippy::too_many_arguments)]
fn katz_centrality<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::alpha)] alpha: f64,
    #[pyo3(from_py_with = arg::beta)] beta: f64,
    weighted: bool,
    #[pyo3(from_py_with = arg::max_iter)] max_iter: u32,
    #[pyo3(from_py_with = arg::tol)] tol: f64,
    normalized: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::katz_centrality(&g, alpha, beta, weighted, max_iter, tol, normalized))
        .py()?
        .to_py(py)
}

/// ``(hubs, authorities)`` of HITS by power iteration (uniform without an edge, or if
/// ``weighted`` without one of positive weight).
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = false, max_iter = 100, tol = 1e-8, normalized = true))]
fn hits<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
    #[pyo3(from_py_with = arg::max_iter)] max_iter: u32,
    #[pyo3(from_py_with = arg::tol)] tol: f64,
    normalized: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::hits(&g, weighted, max_iter, tol, normalized))
        .py()?
        .to_py(py)
}

/// Laplacian centrality: drop in Laplacian energy when a node is removed (undirected graphs).
#[pyfunction]
#[pyo3(signature = (snapshot, *, normalized = true, weighted = false))]
fn laplacian_centrality<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    normalized: bool,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::laplacian_centrality(&g, normalized, weighted))
        .py()?
        .to_py(py)
}

/// VoteRank: up to ``number_of_nodes`` influential spreaders in election order.
#[pyfunction]
#[pyo3(signature = (snapshot, number_of_nodes = None))]
fn voterank<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::number_of_nodes)] number_of_nodes: Option<usize>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::voterank(&g, number_of_nodes))?
        .to_py(py)
}

/// Registers every algorithm function in the native module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($f:ident),* $(,)?) => {$(m.add_function(wrap_pyfunction!($f, m)?)?;)*};
    }
    add!(
        bfs_edges,
        bfs_layers,
        bfs_predecessors,
        bfs_successors,
        dfs_edges,
        dfs_preorder_nodes,
        dfs_postorder_nodes,
        dfs_predecessors,
        dfs_successors,
        descendants,
        ancestors,
        has_path,
        node_connected_component,
        shortest_path_length,
        single_source_shortest_path_length,
        single_target_shortest_path_length,
        single_source_shortest_path,
        multi_source_shortest_path_length,
        voronoi_cells,
        bidirectional_dijkstra,
        astar_path,
        astar_path_length,
        all_pairs_shortest_path_length,
        all_pairs_shortest_path,
        floyd_warshall,
        all_shortest_paths,
        k_shortest_paths,
        eccentricity,
        diameter,
        radius,
        center,
        periphery,
        barycenter,
        average_shortest_path_length,
        wiener_index,
        efficiency,
        global_efficiency,
        local_efficiency,
        connected_components,
        number_connected_components,
        is_connected,
        weakly_connected_components,
        number_weakly_connected_components,
        is_weakly_connected,
        number_strongly_connected_components,
        is_strongly_connected,
        condensation,
        attracting_components,
        number_attracting_components,
        is_attracting_component,
        is_semiconnected,
        biconnected_components,
        biconnected_component_edges,
        is_biconnected,
        isolates,
        number_of_isolates,
        is_isolate,
        degree_centrality,
        in_degree_centrality,
        out_degree_centrality,
        closeness_centrality,
        harmonic_centrality,
        betweenness_centrality,
        betweenness_centrality_subset,
        edge_betweenness_centrality,
        eigenvector_centrality,
        katz_centrality,
        hits,
        laplacian_centrality,
        voterank,
    );
    Ok(())
}

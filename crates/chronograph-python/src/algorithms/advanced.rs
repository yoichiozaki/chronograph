//! Bindings of social network measures, node classification, random walks and the further
//! algorithm families of the library.

use chronograph_core as core;
use core::algorithms as alg;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};

use super::{Out, ToPy, ids, one_or_many, refs};
use crate::cancel::{self, Compute};
use crate::{IntoPyResult, PySnapshot, arg, check_id};

/// The items of any mapping (a `dict` or an object with `items()`), in its order; None for another
/// object. An exception that `items()` raises comes through.
pub(super) fn items<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    match obj.cast::<PyDict>() {
        Ok(d) => Ok(Some(d.items().into_any())),
        Err(_) => obj.getattr_opt("items")?.map(|f| f.call0()).transpose(),
    }
}

/// `(key, value)` pairs of any mapping (see [`items`]).
pub(super) fn mapping_pairs<'py>(
    obj: &Bound<'py, PyAny>,
    what: &str,
) -> PyResult<Vec<(Bound<'py, PyAny>, Bound<'py, PyAny>)>> {
    let pairs =
        items(obj)?.ok_or_else(|| PyTypeError::new_err(format!("{what} must be a mapping")))?;
    cancel::items(&pairs)?
        .map(|item| {
            let item = item?;
            Ok((item.get_item(0)?, item.get_item(1)?))
        })
        .collect()
}

/// `(node, value)` pairs of a mapping keyed by node ID.
fn mapping_items<'py>(
    obj: &Bound<'py, PyAny>,
    what: &str,
) -> PyResult<Vec<(String, Bound<'py, PyAny>)>> {
    mapping_pairs(obj, what)?
        .into_iter()
        .map(|(k, v)| Ok((check_id(&k, what)?, v)))
        .collect()
}

/// `(node, float)` pairs of a mapping keyed by node ID.
fn float_items(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<(String, f64)>> {
    mapping_items(obj, what)?
        .into_iter()
        .map(|(k, v)| Ok((k, arg::read(&v, &format_args!("a value in {what}"))?)))
        .collect()
}

fn pair_refs<T: Copy>(v: &[(String, T)]) -> Vec<(&str, T)> {
    v.iter().map(|(k, x)| (k.as_str(), *x)).collect()
}

fn optional_floats(
    obj: Option<&Bound<'_, PyAny>>,
    what: &str,
) -> PyResult<Option<Vec<(String, f64)>>> {
    obj.map(|o| float_items(o, what)).transpose()
}

fn optional_nodes(obj: Option<&Bound<'_, PyAny>>, what: &str) -> PyResult<Option<Vec<String>>> {
    obj.map(|o| ids(o, what)).transpose()
}

// ---------------------------------------------------------------------------------------------
// Social network measures

/// ``{triad type: count}`` of a directed graph (the sixteen MAN types).
#[pyfunction]
fn triadic_census<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::triadic_census(&g)).py()?.to_py(py)
}

/// Burt's local constraint of ``u`` on ``v``.
#[pyfunction]
#[pyo3(signature = (snapshot, u, v, *, weighted = false))]
fn local_constraint<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    u: &Bound<'_, PyAny>,
    v: &Bound<'_, PyAny>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
    py.compute(move || alg::local_constraint(&g, &u, &v, weighted))
        .py()?
        .to_py(py)
}

macro_rules! per_node {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, nodes = None, *, weighted = false))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            nodes: Option<&Bound<'_, PyAny>>,
            weighted: bool,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let nodes = optional_nodes(nodes, "nodes")?;
            py.compute(move || {
                let nodes = nodes.as_deref().map(refs);
                alg::$name(&g, nodes.as_deref(), weighted)
            })
            .py()?
            .to_py(py)
        }
    };
}

per_node!(
    /// Burt's constraint ``{node: value}`` (NaN for nodes without neighbors).
    constraint
);
per_node!(
    /// Burt's effective size ``{node: value}`` (NaN for nodes without neighbors).
    effective_size
);

// ---------------------------------------------------------------------------------------------
// Node classification

/// Runs a classifier on ``labels`` (``{node: label}``, any hashable labels) and maps the class
/// keys of the result back to the label objects.
fn classify<'py>(
    py: Python<'py>,
    labels: &Bound<'py, PyAny>,
    run: impl FnOnce(&[(&str, &str)]) -> core::Result<alg::NodeMap<std::sync::Arc<str>>> + Send,
) -> Out<'py> {
    let items = mapping_items(labels, "labels")?;
    let keys = PyDict::new(py);
    let mut objects: Vec<Bound<'py, PyAny>> = Vec::new();
    let mut pairs: Vec<(String, String)> = Vec::with_capacity(items.len());
    for (node, label) in items {
        let key = match keys.get_item(&label)? {
            Some(k) => k.extract::<usize>()?,
            None => {
                keys.set_item(&label, objects.len())?;
                objects.push(label);
                objects.len() - 1
            }
        };
        pairs.push((node, key.to_string()));
    }
    let result = py
        .compute(move || {
            let pairs: Vec<(&str, &str)> = pairs
                .iter()
                .map(|(a, b)| (a.as_str(), b.as_str()))
                .collect();
            run(&pairs)
        })
        .py()?;
    let out = PyDict::new(py);
    for (node, key) in result {
        let index: usize = key
            .parse()
            .map_err(|_| PyTypeError::new_err("internal label key"))?;
        out.set_item(PyString::new(py, &node), &objects[index])?;
    }
    Ok(out.into_any())
}

/// Harmonic function label propagation: ``{node: predicted label}``.
#[pyfunction]
#[pyo3(signature = (snapshot, labels, *, max_iter = 30, weighted = false))]
fn harmonic_function<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    labels: &Bound<'py, PyAny>,
    #[pyo3(from_py_with = arg::max_iter)] max_iter: usize,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    classify(py, labels, move |pairs| {
        alg::harmonic_function(&g, pairs, max_iter, weighted)
    })
}

/// Local and global consistency label propagation: ``{node: predicted label}``.
#[pyfunction]
#[pyo3(signature = (snapshot, labels, *, alpha = 0.99, max_iter = 30, weighted = false))]
fn local_and_global_consistency<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    labels: &Bound<'py, PyAny>,
    #[pyo3(from_py_with = arg::alpha)] alpha: f64,
    #[pyo3(from_py_with = arg::max_iter)] max_iter: usize,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    classify(py, labels, move |pairs| {
        alg::local_and_global_consistency(&g, pairs, alpha, max_iter, weighted)
    })
}

// ---------------------------------------------------------------------------------------------
// Walks

/// PageRank with personalization (the semantics of ``networkx.pagerank``), ``{node: score}``.
#[pyfunction]
#[pyo3(signature = (
    snapshot,
    personalization = None,
    *,
    alpha = 0.85,
    max_iter = 100,
    tol = 1e-6,
    nstart = None,
    dangling = None,
    weighted = false
))]
#[allow(clippy::too_many_arguments)]
fn personalized_pagerank<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    personalization: Option<&Bound<'_, PyAny>>,
    #[pyo3(from_py_with = arg::alpha)] alpha: f64,
    #[pyo3(from_py_with = arg::max_iter)] max_iter: u32,
    #[pyo3(from_py_with = arg::tol)] tol: f64,
    nstart: Option<&Bound<'_, PyAny>>,
    dangling: Option<&Bound<'_, PyAny>>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let personalization = optional_floats(personalization, "personalization")?;
    let nstart = optional_floats(nstart, "nstart")?;
    let dangling = optional_floats(dangling, "dangling")?;
    py.compute(move || {
        let personalization = personalization.as_deref().map(pair_refs);
        let nstart = nstart.as_deref().map(pair_refs);
        let dangling = dangling.as_deref().map(pair_refs);
        alg::personalized_pagerank(
            &g,
            personalization.as_deref(),
            alpha,
            max_iter,
            tol,
            nstart.as_deref(),
            dangling.as_deref(),
            weighted,
        )
    })
    .py()?
    .to_py(py)
}

/// Seeded random walks (DeepWalk), one per start node and round.
#[pyfunction]
#[pyo3(signature = (snapshot, walk_length, *, walks_per_node = 1, seed = 0, weighted = false, start = None))]
fn random_walks<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::walk_length)] walk_length: usize,
    #[pyo3(from_py_with = arg::walks_per_node)] walks_per_node: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    weighted: bool,
    start: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let start = optional_nodes(start, "start")?;
    py.compute(move || {
        let start = start.as_deref().map(refs);
        alg::random_walks(
            &g,
            walk_length,
            walks_per_node,
            seed,
            weighted,
            start.as_deref(),
        )
    })
    .py()?
    .to_py(py)
}

/// Seeded node2vec walks with return parameter ``p`` and in-out parameter ``q``.
#[pyfunction]
#[pyo3(signature = (
    snapshot,
    walk_length,
    *,
    walks_per_node = 1,
    p = 1.0,
    q = 1.0,
    seed = 0,
    weighted = false,
    start = None
))]
#[allow(clippy::too_many_arguments)]
fn node2vec_walks<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::walk_length)] walk_length: usize,
    #[pyo3(from_py_with = arg::walks_per_node)] walks_per_node: usize,
    #[pyo3(from_py_with = arg::p)] p: f64,
    #[pyo3(from_py_with = arg::q)] q: f64,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    weighted: bool,
    start: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let start = optional_nodes(start, "start")?;
    py.compute(move || {
        let start = start.as_deref().map(refs);
        alg::node2vec_walks(
            &g,
            walk_length,
            walks_per_node,
            p,
            q,
            seed,
            weighted,
            start.as_deref(),
        )
    })
    .py()?
    .to_py(py)
}

/// Approximate personalized PageRank by push from ``seeds`` (one node or several).
/// LimitExceededError if ``alpha`` and ``epsilon`` are so small that it takes more than ``2**32``
/// pushes.
#[pyfunction]
#[pyo3(signature = (snapshot, seeds, *, alpha = 0.15, epsilon = 1e-4, weighted = false))]
fn approximate_personalized_pagerank<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    seeds: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = arg::alpha)] alpha: f64,
    #[pyo3(from_py_with = arg::epsilon)] epsilon: f64,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let seeds = one_or_many(seeds, "seeds")?;
    py.compute(move || {
        alg::approximate_personalized_pagerank(&g, &refs(&seeds), alpha, epsilon, weighted)
    })
    .py()?
    .to_py(py)
}

/// ``(conductance, nodes)`` of the best prefix of the nodes ordered by decreasing score.
#[pyfunction]
#[pyo3(signature = (snapshot, scores, *, weighted = false))]
fn sweep_cut<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    scores: &Bound<'_, PyAny>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let scores = float_items(scores, "scores")?;
    py.compute(move || alg::sweep_cut(&g, &pair_refs(&scores), weighted))
        .py()?
        .to_py(py)
}

/// PageRank-Nibble: ``(conductance, cluster)`` around ``seeds``; LimitExceededError as for
/// ``approximate_personalized_pagerank``.
#[pyfunction]
#[pyo3(signature = (snapshot, seeds, *, alpha = 0.15, epsilon = 1e-4, weighted = false))]
fn pagerank_nibble<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    seeds: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = arg::alpha)] alpha: f64,
    #[pyo3(from_py_with = arg::epsilon)] epsilon: f64,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let seeds = one_or_many(seeds, "seeds")?;
    py.compute(move || alg::pagerank_nibble(&g, &refs(&seeds), alpha, epsilon, weighted))
        .py()?
        .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Chordal graphs and tree decompositions

macro_rules! plain {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g)).py()?.to_py(py)
        }
    };
}

plain!(
    /// Whether the graph is chordal.
    is_chordal
);
plain!(
    /// The maximal cliques of a chordal graph.
    chordal_graph_cliques
);
plain!(
    /// The treewidth of a chordal graph.
    chordal_graph_treewidth
);
plain!(
    /// ``(width, bags, tree_edges)`` by the minimum-degree heuristic.
    treewidth_min_degree
);
plain!(
    /// ``(width, bags, tree_edges)`` by the minimum-fill-in heuristic.
    treewidth_min_fill_in
);
plain!(
    /// ``(width, bags, tree_edges)`` of an optimal tree decomposition (small components).
    treewidth_exact
);
plain!(
    /// A Hamiltonian path, or None.
    hamiltonian_path
);
plain!(
    /// A Hamiltonian cycle (closed), or None.
    hamiltonian_cycle
);
plain!(
    /// Whether a directed graph is a tournament.
    is_tournament
);
plain!(
    /// A Hamiltonian path of a tournament.
    tournament_hamiltonian_path
);
plain!(
    /// Sorted out-degrees of a directed graph.
    score_sequence
);

/// ``(chordal graph, {node: elimination number})`` by MCS-M.
#[pyfunction]
fn complete_to_chordal_graph<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (h, alpha) = py
        .compute(move || alg::complete_to_chordal_graph(&g))
        .py()?;
    let h = Bound::new(py, super::snapshot_result(h))?.into_any();
    Ok(pyo3::types::PyTuple::new(py, [h, alpha.to_py(py)?])?.into_any())
}

// ---------------------------------------------------------------------------------------------
// Traveling salesman

/// Total weight of a path of node IDs.
#[pyfunction]
#[pyo3(signature = (snapshot, path, *, weighted = true))]
fn path_weight<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    path: &Bound<'_, PyAny>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let path = ids(path, "path")?;
    py.compute(move || alg::path_weight(&g, &refs(&path), weighted))
        .py()?
        .to_py(py)
}

/// A route through ``nodes`` solving the traveling salesman problem on the metric closure.
#[pyfunction]
#[pyo3(signature = (snapshot, nodes = None, *, cycle = true, method = None, weighted = true, seed = 0))]
fn traveling_salesman_problem<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    nodes: Option<&Bound<'_, PyAny>>,
    cycle: bool,
    method: Option<&str>,
    weighted: bool,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let nodes = optional_nodes(nodes, "nodes")?;
    let method = match method {
        Some(m) => alg::TspMethod::parse(m).py()?,
        None if g.is_directed() => alg::TspMethod::TwoOpt,
        None => alg::TspMethod::Christofides,
    };
    py.compute(move || {
        let nodes = nodes.as_deref().map(refs);
        alg::traveling_salesman_problem(&g, nodes.as_deref(), cycle, method, weighted, seed)
    })
    .py()?
    .to_py(py)
}

/// Christofides' tour of a complete undirected graph (closed).
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = true))]
fn christofides<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>, weighted: bool) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::christofides(&g, weighted))
        .py()?
        .to_py(py)
}

/// Nearest-neighbor tour of a complete graph from ``source`` (closed).
#[pyfunction]
#[pyo3(signature = (snapshot, source = None, *, weighted = true))]
fn greedy_tsp<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: Option<&Bound<'_, PyAny>>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let source = source.map(|s| check_id(s, "source")).transpose()?;
    py.compute(move || alg::greedy_tsp(&g, source.as_deref(), weighted))
        .py()?
        .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Feedback arc sets, swaps and small-world measures

/// A feedback arc set (heuristic, or minimum with ``exact``).
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = false, exact = false))]
fn feedback_arc_set<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
    exact: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::feedback_arc_set(&g, weighted, exact))
        .py()?
        .to_py(py)
}

/// ``nswap`` degree-preserving double edge swaps.
#[pyfunction]
#[pyo3(signature = (snapshot, nswap = 1, *, max_tries = 100, seed = 0))]
fn double_edge_swap(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::nswap)] nswap: usize,
    #[pyo3(from_py_with = arg::max_tries)] max_tries: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    Ok(super::snapshot_result(
        py.compute(move || alg::double_edge_swap(&g, nswap, max_tries, seed))
            .py()?,
    ))
}

/// ``(snapshot, swaps kept)`` after ``nswap`` connectivity-preserving double edge swaps.
#[pyfunction]
#[pyo3(signature = (snapshot, nswap = 1, *, seed = 0))]
fn connected_double_edge_swap<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::nswap)] nswap: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (s, kept) = py
        .compute(move || alg::connected_double_edge_swap(&g, nswap, seed))
        .py()?;
    let s = Bound::new(py, super::snapshot_result(s))?.into_any();
    Ok(pyo3::types::PyTuple::new(py, [s, kept.to_py(py)?])?.into_any())
}

/// ``nswap`` degree-preserving three-edge swaps of a directed graph.
#[pyfunction]
#[pyo3(signature = (snapshot, *, nswap = 1, max_tries = 100, seed = 0))]
fn directed_edge_swap(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::nswap)] nswap: usize,
    #[pyo3(from_py_with = arg::max_tries)] max_tries: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    Ok(super::snapshot_result(
        py.compute(move || alg::directed_edge_swap(&g, nswap, max_tries, seed))
            .py()?,
    ))
}

/// A degree-preserving random reference graph.
#[pyfunction]
#[pyo3(signature = (snapshot, *, niter = 1, connectivity = true, seed = 0))]
fn random_reference(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::niter)] niter: usize,
    connectivity: bool,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    Ok(super::snapshot_result(
        py.compute(move || alg::random_reference(&g, niter, connectivity, seed))
            .py()?,
    ))
}

/// A degree-preserving lattice reference graph.
#[pyfunction]
#[pyo3(signature = (snapshot, *, niter = 5, connectivity = true, seed = 0))]
fn lattice_reference(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::niter)] niter: usize,
    connectivity: bool,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    Ok(super::snapshot_result(
        py.compute(move || alg::lattice_reference(&g, niter, connectivity, seed))
            .py()?,
    ))
}

/// The small-world coefficient sigma.
#[pyfunction]
#[pyo3(signature = (snapshot, *, niter = 100, nrand = 10, seed = 0))]
fn sigma<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::niter)] niter: usize,
    #[pyo3(from_py_with = arg::nrand)] nrand: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::sigma(&g, niter, nrand, seed))
        .py()?
        .to_py(py)
}

/// The small-world coefficient omega.
#[pyfunction]
#[pyo3(signature = (snapshot, *, niter = 5, nrand = 10, seed = 0))]
fn omega<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::niter)] niter: usize,
    #[pyo3(from_py_with = arg::nrand)] nrand: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::omega(&g, niter, nrand, seed))
        .py()?
        .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Polynomials and miscellaneous measures

plain!(
    /// ``{(i, j): coefficient of x**i * y**j}`` of the Tutte polynomial.
    tutte_polynomial
);
plain!(
    /// Coefficients ``[a0, a1, ...]`` of the chromatic polynomial.
    chromatic_polynomial
);
plain!(
    /// Communicability betweenness centrality ``{node: value}``.
    communicability_betweenness_centrality
);

/// The Markov blanket of ``node`` in a directed graph.
#[pyfunction]
fn markov_blanket<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    node: &Bound<'_, PyAny>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let node = check_id(node, "node")?;
    py.compute(move || alg::markov_blanket(&g, &node))
        .py()?
        .to_py(py)
}

/// ``(clique, weight)`` of a maximum weight clique (node ``weights``, default 1 each).
#[pyfunction]
#[pyo3(signature = (snapshot, weights = None))]
fn max_weight_clique<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weights: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let weights: Option<Vec<(String, u64)>> = weights
        .map(|w| {
            mapping_items(w, "weights")?
                .into_iter()
                .map(|(k, v)| Ok((k, crate::check_weight(&v)?)))
                .collect::<PyResult<Vec<_>>>()
        })
        .transpose()?;
    py.compute(move || {
        let weights = weights.as_deref().map(pair_refs);
        alg::max_weight_clique(&g, weights.as_deref())
    })
    .py()?
    .to_py(py)
}

/// ``(row_ind, col_ind)`` of an optimal assignment for a cost matrix (SciPy semantics). Total
/// costs are compared exactly, whatever the magnitudes of the costs.
#[pyfunction]
#[pyo3(signature = (cost, *, maximize = false))]
fn linear_sum_assignment<'py>(
    py: Python<'py>,
    #[pyo3(from_py_with = arg::cost)] cost: Vec<Vec<f64>>,
    maximize: bool,
) -> Out<'py> {
    py.compute(move || alg::linear_sum_assignment(&cost, maximize))
        .py()?
        .to_py(py)
}

/// The neighbourhood function ``[N(0), N(1), ...]`` (exact or HyperANF).
#[pyfunction]
#[pyo3(signature = (snapshot, *, exact = false, log2m = 10, seed = 0, max_distance = None))]
fn neighborhood_function<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    exact: bool,
    #[pyo3(from_py_with = arg::log2m)] log2m: u32,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    #[pyo3(from_py_with = arg::max_distance)] max_distance: Option<usize>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::neighborhood_function(&g, exact, log2m, seed, max_distance))
        .py()?
        .to_py(py)
}

/// The effective diameter (exact or HyperANF).
#[pyfunction]
#[pyo3(signature = (snapshot, alpha = 0.9, *, exact = false, log2m = 10, seed = 0))]
fn effective_diameter<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::alpha)] alpha: f64,
    exact: bool,
    #[pyo3(from_py_with = arg::log2m)] log2m: u32,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::effective_diameter(&g, alpha, exact, log2m, seed))
        .py()?
        .to_py(py)
}

/// Leiden communities (``metric``: ``"cpm"`` or ``"modularity"``).
#[pyfunction]
#[pyo3(signature = (
    snapshot,
    *,
    resolution = 1.0,
    metric = "cpm",
    theta = 0.01,
    max_level = None,
    seed = 0,
    weighted = false
))]
#[allow(clippy::too_many_arguments)]
fn leiden_communities<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::resolution)] resolution: f64,
    metric: &str,
    #[pyo3(from_py_with = arg::theta)] theta: f64,
    #[pyo3(from_py_with = arg::max_level)] max_level: Option<usize>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let metric = metric.to_owned();
    py.compute(move || {
        alg::leiden_communities(&g, resolution, &metric, theta, max_level, seed, weighted)
    })
    .py()?
    .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Planarity

plain!(
    /// Whether the graph is planar.
    is_planar
);

/// ``(True, {node: clockwise neighbors})`` or ``(False, Kuratowski edges or None)``.
#[pyfunction]
#[pyo3(signature = (snapshot, counterexample = false))]
fn check_planarity<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    counterexample: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let result = py
        .compute(move || alg::check_planarity(&g, counterexample))
        .py()?;
    let (flag, data) = match result {
        alg::Planarity::Planar(embedding) => (true, embedding.to_py(py)?),
        alg::Planarity::NonPlanar(edges) => (false, edges.to_py(py)?),
    };
    Ok(pyo3::types::PyTuple::new(py, [flag.to_py(py)?, data])?.into_any())
}

// ---------------------------------------------------------------------------------------------
// Layouts

type Center = (f64, f64);

fn align_horizontal(align: &str) -> PyResult<bool> {
    match align {
        "vertical" => Ok(false),
        "horizontal" => Ok(true),
        other => Err(core::Error::InvalidArgument(format!(
            "align must be \"vertical\" or \"horizontal\", got {other:?}"
        )))
        .py(),
    }
}

/// Nodes evenly spaced on a circle.
#[pyfunction]
#[pyo3(signature = (snapshot, *, scale = 1.0, center = None))]
fn circular_layout<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::scale)] scale: f64,
    #[pyo3(from_py_with = arg::center)] center: Option<Center>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let center = center.unwrap_or((0.0, 0.0));
    py.compute(move || alg::circular_layout(&g, scale, center))
        .py()?
        .to_py(py)
}

/// Nodes on concentric circles, one per shell of ``nlist``.
#[pyfunction]
#[pyo3(signature = (snapshot, nlist = None, *, scale = 1.0, center = None, rotate = None))]
fn shell_layout<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    nlist: Option<&Bound<'_, PyAny>>,
    #[pyo3(from_py_with = arg::scale)] scale: f64,
    #[pyo3(from_py_with = arg::center)] center: Option<Center>,
    #[pyo3(from_py_with = arg::rotate)] rotate: Option<f64>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let center = center.unwrap_or((0.0, 0.0));
    let shells = nlist.map(|n| super::groups(n, "nlist")).transpose()?;
    py.compute(move || {
        let shells = shells.as_deref().map(super::group_refs);
        alg::shell_layout(&g, shells.as_deref(), scale, center, rotate)
    })
    .py()?
    .to_py(py)
}

/// Uniformly random positions in the unit square (seeded).
#[pyfunction]
#[pyo3(signature = (snapshot, *, center = None, seed = 0))]
fn random_layout<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::center)] center: Option<Center>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let center = center.unwrap_or((0.0, 0.0));
    py.compute(move || alg::random_layout(&g, center, seed))
        .py()?
        .to_py(py)
}

/// Fruchterman-Reingold force-directed positions (seeded).
#[pyfunction]
#[pyo3(signature = (
    snapshot,
    *,
    k = None,
    iterations = 50,
    threshold = 1e-4,
    weighted = false,
    scale = 1.0,
    center = None,
    seed = 0
))]
#[allow(clippy::too_many_arguments)]
fn spring_layout<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::k)] k: Option<f64>,
    #[pyo3(from_py_with = arg::iterations)] iterations: usize,
    #[pyo3(from_py_with = arg::threshold)] threshold: f64,
    weighted: bool,
    #[pyo3(from_py_with = arg::scale)] scale: f64,
    #[pyo3(from_py_with = arg::center)] center: Option<Center>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let center = center.unwrap_or((0.0, 0.0));
    py.compute(move || {
        alg::spring_layout(&g, k, iterations, threshold, weighted, scale, center, seed)
    })
    .py()?
    .to_py(py)
}

/// Kamada-Kawai positions (stress majorization of graph distances).
#[pyfunction]
#[pyo3(signature = (snapshot, *, iterations = 300, weighted = true, scale = 1.0, center = None))]
fn kamada_kawai_layout<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::iterations)] iterations: usize,
    weighted: bool,
    #[pyo3(from_py_with = arg::scale)] scale: f64,
    #[pyo3(from_py_with = arg::center)] center: Option<Center>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let center = center.unwrap_or((0.0, 0.0));
    py.compute(move || alg::kamada_kawai_layout(&g, iterations, weighted, scale, center))
        .py()?
        .to_py(py)
}

/// Positions from the Laplacian eigenvectors.
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = false, scale = 1.0, center = None))]
fn spectral_layout<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
    #[pyo3(from_py_with = arg::scale)] scale: f64,
    #[pyo3(from_py_with = arg::center)] center: Option<Center>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let center = center.unwrap_or((0.0, 0.0));
    py.compute(move || alg::spectral_layout(&g, weighted, scale, center))
        .py()?
        .to_py(py)
}

/// ``nodes`` on one line, the rest on a parallel line.
#[pyfunction]
#[pyo3(signature = (
    snapshot,
    nodes,
    *,
    align = "vertical",
    scale = 1.0,
    center = None,
    aspect_ratio = 1.3333333333333333
))]
fn bipartite_layout<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    nodes: &Bound<'_, PyAny>,
    align: &str,
    #[pyo3(from_py_with = arg::scale)] scale: f64,
    #[pyo3(from_py_with = arg::center)] center: Option<Center>,
    #[pyo3(from_py_with = arg::aspect_ratio)] aspect_ratio: f64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let center = center.unwrap_or((0.0, 0.0));
    let nodes = ids(nodes, "nodes")?;
    let horizontal = align_horizontal(align)?;
    py.compute(move || {
        alg::bipartite_layout(&g, &refs(&nodes), horizontal, scale, center, aspect_ratio)
    })
    .py()?
    .to_py(py)
}

/// One line per layer of ``subset_key`` (a mapping ``{layer: nodes}``).
#[pyfunction]
#[pyo3(signature = (snapshot, subset_key, *, align = "vertical", scale = 1.0, center = None))]
fn multipartite_layout<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    subset_key: &Bound<'_, PyAny>,
    align: &str,
    #[pyo3(from_py_with = arg::scale)] scale: f64,
    #[pyo3(from_py_with = arg::center)] center: Option<Center>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let center = center.unwrap_or((0.0, 0.0));
    let horizontal = align_horizontal(align)?;
    let mut layers: Vec<(i64, Vec<String>)> = Vec::new();
    for (key, members) in mapping_pairs(subset_key, "subset_key")? {
        let layer: i64 = arg::read(&key, &"a layer of subset_key")?;
        layers.push((layer, ids(&members, "layer")?));
    }
    py.compute(move || {
        let layers: Vec<(i64, Vec<&str>)> = layers.iter().map(|(k, v)| (*k, refs(v))).collect();
        alg::multipartite_layout(&g, &layers, horizontal, scale, center)
    })
    .py()?
    .to_py(py)
}

/// Nodes along a spiral.
#[pyfunction]
#[pyo3(signature = (snapshot, *, scale = 1.0, center = None, resolution = 0.35, equidistant = false))]
fn spiral_layout<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::scale)] scale: f64,
    #[pyo3(from_py_with = arg::center)] center: Option<Center>,
    #[pyo3(from_py_with = arg::resolution)] resolution: f64,
    equidistant: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let center = center.unwrap_or((0.0, 0.0));
    py.compute(move || alg::spiral_layout(&g, scale, center, resolution, equidistant))
        .py()?
        .to_py(py)
}

/// Registers the functions of this module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($f:ident),* $(,)?) => {$(m.add_function(wrap_pyfunction!($f, m)?)?;)*};
    }
    add!(
        triadic_census,
        local_constraint,
        constraint,
        effective_size,
        harmonic_function,
        local_and_global_consistency,
        personalized_pagerank,
        random_walks,
        node2vec_walks,
        approximate_personalized_pagerank,
        sweep_cut,
        pagerank_nibble,
        is_chordal,
        chordal_graph_cliques,
        chordal_graph_treewidth,
        complete_to_chordal_graph,
        treewidth_min_degree,
        treewidth_min_fill_in,
        treewidth_exact,
        path_weight,
        traveling_salesman_problem,
        christofides,
        greedy_tsp,
        hamiltonian_path,
        hamiltonian_cycle,
        is_tournament,
        tournament_hamiltonian_path,
        score_sequence,
        feedback_arc_set,
        double_edge_swap,
        connected_double_edge_swap,
        directed_edge_swap,
        random_reference,
        lattice_reference,
        sigma,
        omega,
        tutte_polynomial,
        chromatic_polynomial,
        communicability_betweenness_centrality,
        markov_blanket,
        max_weight_clique,
        linear_sum_assignment,
        neighborhood_function,
        effective_diameter,
        leiden_communities,
        is_planar,
        check_planarity,
        circular_layout,
        shell_layout,
        random_layout,
        spring_layout,
        kamada_kawai_layout,
        spectral_layout,
        bipartite_layout,
        multipartite_layout,
        spiral_layout,
    );
    Ok(())
}

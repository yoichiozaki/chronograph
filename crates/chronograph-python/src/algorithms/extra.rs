//! Bindings of community detection, isomorphism, graph hashing, spectral measures and graph
//! operators.

use std::collections::HashMap;

use chronograph_core as core;
use core::algorithms as alg;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;

use super::advanced::mapping;
use super::{Out, ToPy, group_refs, groups, ids, pair_refs, pairs, refs, snapshot_result};
use crate::cancel::{self, Compute, Objects};
use crate::{IntoPyResult, PySnapshot, arg, check_id};

// ---------------------------------------------------------------------------------------------
// Communities

/// Whether ``communities`` partitions the nodes (every node in exactly one community; empty
/// communities do not matter, but ``quotient_graph`` rejects them).
#[pyfunction]
fn is_partition<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    communities: &Bound<'_, PyAny>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let c = groups(communities, "communities")?;
    py.compute(move || alg::is_partition(&g, &group_refs(&c)))
        .py()?
        .to_py(py)
}

/// Modularity of a partition of the nodes (NaN without edges).
#[pyfunction]
#[pyo3(signature = (snapshot, communities, *, resolution = 1.0, weighted = false))]
fn modularity<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    communities: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = arg::resolution)] resolution: f64,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let c = groups(communities, "communities")?;
    py.compute(move || alg::modularity(&g, &group_refs(&c), resolution, weighted))
        .py()?
        .to_py(py)
}

/// ``(coverage, performance)`` of a partition of the nodes.
#[pyfunction]
fn partition_quality<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    communities: &Bound<'_, PyAny>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let c = groups(communities, "communities")?;
    py.compute(move || alg::partition_quality(&g, &group_refs(&c)))
        .py()?
        .to_py(py)
}

/// Louvain communities (seeded local moving and aggregation).
#[pyfunction]
#[pyo3(signature = (snapshot, *, resolution = 1.0, threshold = 1e-7, seed = 0, weighted = false))]
fn louvain_communities<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::resolution)] resolution: f64,
    #[pyo3(from_py_with = arg::threshold)] threshold: f64,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::louvain_communities(&g, resolution, threshold, seed, weighted))
        .py()?
        .to_py(py)
}

/// Greedy modularity communities (Clauset, Newman and Moore).
#[pyfunction]
#[pyo3(signature = (snapshot, *, resolution = 1.0, cutoff = 1, best_n = None, weighted = false))]
fn greedy_modularity_communities<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::resolution)] resolution: f64,
    #[pyo3(from_py_with = arg::cutoff)] cutoff: usize,
    #[pyo3(from_py_with = arg::best_n)] best_n: Option<usize>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::greedy_modularity_communities(&g, resolution, cutoff, best_n, weighted))
        .py()?
        .to_py(py)
}

/// Semi-synchronous label propagation communities (deterministic).
#[pyfunction]
fn label_propagation_communities<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::label_propagation_communities(&g))
        .py()?
        .to_py(py)
}

/// Asynchronous label propagation communities (seeded).
#[pyfunction]
#[pyo3(signature = (snapshot, *, seed = 0, weighted = false))]
fn asyn_lpa_communities<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::asyn_lpa_communities(&g, seed, weighted))
        .py()?
        .to_py(py)
}

/// Fast label propagation communities (seeded).
#[pyfunction]
#[pyo3(signature = (snapshot, *, seed = 0, weighted = false))]
fn fast_label_propagation_communities<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::fast_label_propagation_communities(&g, seed, weighted))
        .py()?
        .to_py(py)
}

/// k-clique percolation communities. Unless a greedy coloring rules out k-cliques, every maximal
/// clique is enumerated: their number can grow exponentially, also when the result is empty.
#[pyfunction]
fn k_clique_communities<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::k)] k: usize,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::k_clique_communities(&g, k))
        .py()?
        .to_py(py)
}

/// The partitions of the Girvan-Newman hierarchy (the first ``levels``, or all).
#[pyfunction]
#[pyo3(signature = (snapshot, levels = None, *, weighted = false))]
fn girvan_newman<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::levels)] levels: Option<usize>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let levels = levels.unwrap_or(usize::MAX);
    py.compute(move || alg::girvan_newman(&g, levels, weighted))
        .py()?
        .to_py(py)
}

/// Kernighan-Lin bisection, from ``partition`` (a pair of node collections) or a random half.
#[pyfunction]
#[pyo3(signature = (snapshot, partition = None, *, max_iter = 10, seed = 0, weighted = false))]
fn kernighan_lin_bisection<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    partition: Option<&Bound<'_, PyAny>>,
    #[pyo3(from_py_with = arg::max_iter)] max_iter: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let side = match partition {
        None => None,
        Some(p) => {
            let halves = groups(p, "partition")?;
            let [a, b] = <[Vec<String>; 2]>::try_from(halves).map_err(|_| {
                PyTypeError::new_err("partition must be a pair of node collections")
            })?;
            let in_a: std::collections::HashSet<&str> = a.iter().map(String::as_str).collect();
            let in_b: std::collections::HashSet<&str> = b.iter().map(String::as_str).collect();
            for id in a.iter().chain(&b) {
                if !g.has_node(id) {
                    return Err(core::Error::NodeNotFound(id.clone())).py();
                }
            }
            if in_a.len() != a.len()
                || in_b.len() != b.len()
                || in_a.iter().any(|x| in_b.contains(x))
                || in_a.len() + in_b.len() != g.node_count()
            {
                return Err(core::Error::InvalidArgument(
                    "partition must split the nodes into two disjoint sides".into(),
                ))
                .py();
            }
            Some(a)
        }
    };
    py.compute(move || {
        let side = side.as_deref().map(refs);
        alg::kernighan_lin_bisection(&g, side.as_deref(), max_iter, seed, weighted)
    })
    .py()?
    .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Isomorphism and hashing

/// Whether two graphs are isomorphic (with equal edge weights if ``weighted``).
#[pyfunction]
#[pyo3(signature = (a, b, *, weighted = false))]
fn is_isomorphic<'py>(
    py: Python<'py>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
    weighted: bool,
) -> Out<'py> {
    let (a, b) = (a.inner.clone(), b.inner.clone());
    py.compute(move || alg::is_isomorphic(&a, &b, weighted))
        .py()?
        .to_py(py)
}

/// An isomorphism ``{node of a: node of b}``, or None.
#[pyfunction]
#[pyo3(signature = (a, b, *, weighted = false))]
fn find_isomorphism<'py>(
    py: Python<'py>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
    weighted: bool,
) -> Out<'py> {
    let (a, b) = (a.inner.clone(), b.inner.clone());
    py.compute(move || alg::find_isomorphism(&a, &b, weighted))
        .py()?
        .to_py(py)
}

/// Every isomorphism (at most ``limit``) as ``{node of a: node of b}`` dicts.
#[pyfunction]
#[pyo3(signature = (a, b, *, weighted = false, limit = None))]
fn all_isomorphisms<'py>(
    py: Python<'py>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
    weighted: bool,
    #[pyo3(from_py_with = arg::limit)] limit: Option<usize>,
) -> Out<'py> {
    let (a, b) = (a.inner.clone(), b.inner.clone());
    py.compute(move || alg::all_isomorphisms(&a, &b, weighted, limit))
        .py()?
        .to_py(py)
}

/// Embeddings ``{pattern node: host node}`` of ``pattern`` in ``host`` (induced or not).
#[pyfunction]
#[pyo3(signature = (host, pattern, *, induced = true, weighted = false, limit = None))]
fn subgraph_isomorphisms<'py>(
    py: Python<'py>,
    host: PyRef<'_, PySnapshot>,
    pattern: PyRef<'_, PySnapshot>,
    induced: bool,
    weighted: bool,
    #[pyo3(from_py_with = arg::limit)] limit: Option<usize>,
) -> Out<'py> {
    let (h, p) = (host.inner.clone(), pattern.inner.clone());
    py.compute(move || alg::subgraph_isomorphisms(&h, &p, induced, weighted, limit))
        .py()?
        .to_py(py)
}

/// Whether ``pattern`` embeds in ``host`` (as an induced subgraph if ``induced``).
#[pyfunction]
#[pyo3(signature = (host, pattern, *, induced = true, weighted = false))]
fn is_subgraph_isomorphic<'py>(
    py: Python<'py>,
    host: PyRef<'_, PySnapshot>,
    pattern: PyRef<'_, PySnapshot>,
    induced: bool,
    weighted: bool,
) -> Out<'py> {
    let (h, p) = (host.inner.clone(), pattern.inner.clone());
    py.compute(move || alg::is_subgraph_isomorphic(&h, &p, induced, weighted))
        .py()?
        .to_py(py)
}

/// False when degrees, triangles or maximal cliques per node prove the graphs non-isomorphic. The
/// cliques are counted one by one, which can take exponential time.
#[pyfunction]
fn could_be_isomorphic<'py>(
    py: Python<'py>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
) -> Out<'py> {
    let (a, b) = (a.inner.clone(), b.inner.clone());
    py.compute(move || alg::could_be_isomorphic(&a, &b))
        .py()?
        .to_py(py)
}

/// ``{node: str(label)}`` from a mapping of node labels.
fn node_labels(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Option<HashMap<String, String>>> {
    let Some(obj) = obj else { return Ok(None) };
    let labels = mapping(obj, "node_labels", |node, label| {
        Ok((check_id(node, "node")?, label.str()?.to_str()?.to_owned()))
    })?;
    Ok(Some(labels.into_iter().collect()))
}

/// Weisfeiler-Lehman graph hash (identical to NetworkX 3.5+).
#[pyfunction]
#[pyo3(signature = (snapshot, *, iterations = 3, digest_size = 16, weighted = false, node_labels = None))]
fn weisfeiler_lehman_graph_hash<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::iterations)] iterations: usize,
    #[pyo3(from_py_with = arg::digest_size)] digest_size: usize,
    weighted: bool,
    node_labels: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let labels = self::node_labels(node_labels)?;
    py.compute(move || {
        alg::weisfeiler_lehman_graph_hash(&g, iterations, digest_size, weighted, labels.as_ref())
    })
    .py()?
    .to_py(py)
}

/// Weisfeiler-Lehman subgraph hashes of every node (identical to NetworkX 3.5+).
#[pyfunction]
#[pyo3(signature = (
    snapshot,
    *,
    iterations = 3,
    digest_size = 16,
    weighted = false,
    node_labels = None,
    include_initial_labels = false
))]
fn weisfeiler_lehman_subgraph_hashes<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::iterations)] iterations: usize,
    #[pyo3(from_py_with = arg::digest_size)] digest_size: usize,
    weighted: bool,
    node_labels: Option<&Bound<'_, PyAny>>,
    include_initial_labels: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let labels = self::node_labels(node_labels)?;
    py.compute(move || {
        alg::weisfeiler_lehman_subgraph_hashes(
            &g,
            iterations,
            digest_size,
            weighted,
            labels.as_ref(),
            include_initial_labels,
        )
    })
    .py()?
    .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Spectral measures

macro_rules! spectral {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, *, weighted = false, normalized = false))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            weighted: bool,
            normalized: bool,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g, weighted, normalized)).py()?.to_py(py)
        }
    };
}

spectral!(
    /// Laplacian eigenvalues, ascending (of the normalized Laplacian if ``normalized``): 0 for
    /// each component, and each other one with a small relative error at any weight scale.
    laplacian_spectrum
);
spectral!(
    /// Second smallest Laplacian eigenvalue (0 if disconnected, with ``weighted`` by the edges of
    /// positive weight).
    algebraic_connectivity
);
spectral!(
    /// Unit eigenvector of the algebraic connectivity, ``{node: value}``, whose first nonzero
    /// value is positive; of a repeated eigenvalue, the direction of the first node's projection.
    /// NotConnectedError for a disconnected graph, with ``weighted`` also if only edges of weight
    /// 0 connect it.
    fiedler_vector
);
spectral!(
    /// Nodes ordered component by component along the Fiedler vector, ties by ID; edges of weight
    /// 0 do not connect a component with ``weighted``.
    spectral_ordering
);

macro_rules! weighted_only {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, *, weighted = false))]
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

weighted_only!(
    /// Adjacency eigenvalues, ascending.
    adjacency_spectrum
);
weighted_only!(
    /// Kirchhoff index: the sum of resistance distances over all node pairs.
    effective_graph_resistance
);
weighted_only!(
    /// Kemeny's constant of the random walk on the graph: the mean number of steps to a node drawn
    /// from the stationary distribution, with a small relative error at any weight scale.
    kemeny_constant
);

macro_rules! unit_adjacency {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g)).py()?.to_py(py)
        }
    };
}

unit_adjacency!(
    /// Subgraph centrality ``{node: exp(A)[node][node]}``; LimitExceededError if a value is not
    /// a float.
    subgraph_centrality
);
unit_adjacency!(
    /// Estrada index: the trace of ``exp(A)``; LimitExceededError if it is not a float.
    estrada_index
);
unit_adjacency!(
    /// Communicability ``{u: {v: exp(A)[u][v]}}``.
    communicability
);

/// Effective resistance between ``u`` and ``v`` (edge weights as resistances if ``weighted``).
#[pyfunction]
#[pyo3(signature = (snapshot, u, v, *, weighted = false))]
fn resistance_distance<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    u: &Bound<'_, PyAny>,
    v: &Bound<'_, PyAny>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
    py.compute(move || alg::resistance_distance(&g, &u, &v, weighted))
        .py()?
        .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Operators

macro_rules! unary {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name(py: Python<'_>, snapshot: PyRef<'_, PySnapshot>) -> PyResult<PySnapshot> {
            let g = snapshot.inner.clone();
            Ok(snapshot_result(py.compute(move || alg::$name(&g)).py()?))
        }
    };
}

macro_rules! binary {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name(
            py: Python<'_>,
            a: PyRef<'_, PySnapshot>,
            b: PyRef<'_, PySnapshot>,
        ) -> PyResult<PySnapshot> {
            let (a, b) = (a.inner.clone(), b.inner.clone());
            Ok(snapshot_result(py.compute(move || alg::$name(&a, &b)).py()?))
        }
    };
}

macro_rules! product {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (a, b, *, separator = ","))]
        fn $name(
            py: Python<'_>,
            a: PyRef<'_, PySnapshot>,
            b: PyRef<'_, PySnapshot>,
            separator: &str,
        ) -> PyResult<PySnapshot> {
            let (a, b, sep) = (a.inner.clone(), b.inner.clone(), separator.to_owned());
            Ok(snapshot_result(py.compute(move || alg::$name(&a, &b, &sep)).py()?))
        }
    };
}

/// The subgraph induced by ``nodes``, with their attributes.
#[pyfunction]
fn subgraph(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    nodes: &Bound<'_, PyAny>,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    let v = ids(nodes, "nodes")?;
    Ok(snapshot_result(
        py.compute(move || alg::subgraph(&g, &refs(&v))).py()?,
    ))
}

/// The subgraph formed by ``edges`` and their endpoints, with their attributes.
#[pyfunction]
fn edge_subgraph(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    edges: &Bound<'_, PyAny>,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    let e = pairs(edges)?;
    Ok(snapshot_result(
        py.compute(move || alg::edge_subgraph(&g, &pair_refs(&e)))
            .py()?,
    ))
}

/// The subgraph induced by the nodes within ``radius`` of ``n`` (hops unless ``weighted``),
/// with their attributes.
#[pyfunction]
#[pyo3(signature = (snapshot, n, radius = 1, *, center = true, undirected = false, weighted = false))]
fn ego_graph(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    n: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = arg::radius)] radius: u128,
    center: bool,
    undirected: bool,
    weighted: bool,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    let n = check_id(n, "n")?;
    Ok(snapshot_result(
        py.compute(move || alg::ego_graph(&g, &n, radius, center, undirected, weighted))
            .py()?,
    ))
}

unary!(
    /// The complement graph (no self-loops).
    complement
);
unary!(
    /// The directed graph with every edge reversed (attributes kept).
    reverse
);
unary!(
    /// The directed graph with both orientations of every undirected edge (attributes kept on
    /// both).
    to_directed
);

/// The undirected graph of a directed one (``reciprocal``: keep only mutual edges).
#[pyfunction]
#[pyo3(signature = (snapshot, *, reciprocal = false))]
fn to_undirected(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    reciprocal: bool,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    Ok(snapshot_result(
        py.compute(move || alg::to_undirected(&g, reciprocal))
            .py()?,
    ))
}

binary!(
    /// Union of two graphs with disjoint node sets (attributes kept).
    union
);
binary!(
    /// Union with nodes renamed ``"0-<id>"`` and ``"1-<id>"`` (attributes kept).
    disjoint_union
);
binary!(
    /// Both graphs merged (``b``'s weights and attribute values win on shared nodes and edges).
    compose
);
binary!(
    /// The nodes and edges present in both graphs (with ``a``'s weights).
    intersection
);
binary!(
    /// The nodes of ``a`` with its edges that are not edges of ``b``.
    difference
);
binary!(
    /// The nodes of both graphs with the edges in exactly one of them.
    symmetric_difference
);

/// Line graph: a node ``u<separator>v`` per edge. InvalidValueError if two edges would get the same
/// ID: choose another ``separator``. A character that is in no ID is always safe.
#[pyfunction]
#[pyo3(signature = (snapshot, *, separator = "|"))]
fn line_graph(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    separator: &str,
) -> PyResult<PySnapshot> {
    let (g, sep) = (snapshot.inner.clone(), separator.to_owned());
    Ok(snapshot_result(
        py.compute(move || alg::line_graph(&g, &sep)).py()?,
    ))
}

/// The ``k``-th power of an undirected graph: an edge between every two nodes within ``k`` hops.
#[pyfunction]
fn power(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::k)] k: u128,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    Ok(snapshot_result(py.compute(move || alg::power(&g, k)).py()?))
}

product!(
    /// Cartesian product; product nodes are ``a<separator>b``. InvalidValueError if two of them would
    /// get the same ID: choose another ``separator``. A character that is in no ID is always safe.
    cartesian_product
);
product!(
    /// Tensor (categorical) product (see ``cartesian_product`` for the IDs).
    tensor_product
);
product!(
    /// Strong product (see ``cartesian_product`` for the IDs).
    strong_product
);
product!(
    /// Lexicographic product (see ``cartesian_product`` for the IDs).
    lexicographic_product
);

/// ``v`` contracted into ``u``.
#[pyfunction]
#[pyo3(signature = (snapshot, u, v, *, self_loops = true))]
fn contracted_nodes(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    u: &Bound<'_, PyAny>,
    v: &Bound<'_, PyAny>,
    self_loops: bool,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    let (u, v) = (check_id(u, "u")?, check_id(v, "v")?);
    Ok(snapshot_result(
        py.compute(move || alg::contracted_nodes(&g, &u, &v, self_loops))
            .py()?,
    ))
}

/// Quotient graph of a partition (one node per block, named by its smallest member, so that no
/// block may be empty).
/// ``LimitExceededError`` if a block edge's total weight exceeds ``2**64 - 1``.
#[pyfunction]
#[pyo3(signature = (snapshot, partition, *, weighted = false))]
fn quotient_graph(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    partition: &Bound<'_, PyAny>,
    weighted: bool,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    let blocks = groups(partition, "partition")?;
    Ok(snapshot_result(
        py.compute(move || alg::quotient_graph(&g, &group_refs(&blocks), weighted))
            .py()?,
    ))
}

/// Nodes renamed by a mapping ``{old: new}`` or a callable ``old -> new`` (attributes kept).
/// NodeNotFoundError if the mapping names an unknown node.
#[pyfunction]
fn relabel_nodes(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    mapping: &Bound<'_, PyAny>,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    let mut map = HashMap::new();
    if mapping.is_callable() {
        for id in g.nodes() {
            cancel::check(py)?;
            let new = mapping.call1((&*id,))?;
            map.insert(id.to_string(), check_id(&new, "new label")?);
        }
    } else {
        let mut entries = cancel::entries(mapping)?
            .ok_or_else(|| PyTypeError::new_err("mapping must be a mapping or a callable"))?;
        let objects = Objects::default();
        while let Some(entry) = objects.read(py, &mut entries)? {
            let (old, new) = entry?;
            map.insert(check_id(&old, "old label")?, check_id(&new, "new label")?);
        }
    }
    Ok(snapshot_result(
        py.compute(move || alg::relabel_nodes(&g, &map)).py()?,
    ))
}

/// Registers the functions of this module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($f:ident),* $(,)?) => {$(m.add_function(wrap_pyfunction!($f, m)?)?;)*};
    }
    add!(
        is_partition,
        modularity,
        partition_quality,
        louvain_communities,
        greedy_modularity_communities,
        label_propagation_communities,
        asyn_lpa_communities,
        fast_label_propagation_communities,
        k_clique_communities,
        girvan_newman,
        kernighan_lin_bisection,
        is_isomorphic,
        find_isomorphism,
        all_isomorphisms,
        subgraph_isomorphisms,
        is_subgraph_isomorphic,
        could_be_isomorphic,
        weisfeiler_lehman_graph_hash,
        weisfeiler_lehman_subgraph_hashes,
        laplacian_spectrum,
        adjacency_spectrum,
        algebraic_connectivity,
        fiedler_vector,
        spectral_ordering,
        subgraph_centrality,
        estrada_index,
        communicability,
        resistance_distance,
        effective_graph_resistance,
        kemeny_constant,
        subgraph,
        edge_subgraph,
        ego_graph,
        complement,
        reverse,
        to_directed,
        to_undirected,
        union,
        disjoint_union,
        compose,
        intersection,
        difference,
        symmetric_difference,
        line_graph,
        power,
        cartesian_product,
        tensor_product,
        strong_product,
        lexicographic_product,
        contracted_nodes,
        quotient_graph,
        relabel_nodes,
    );
    Ok(())
}
